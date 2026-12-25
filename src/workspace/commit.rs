//! The panel where changes are looked through and committed.

use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Textarea, TextareaState},
    menu::ContextMenuExt as _,
};

use super::{compare::Source, history::when, lists::Lists, vcs::{self, count}, *};
use crate::git::{Change, Commit, Kind, Unfinished};

actions!([ShowCommit]);

/// What tells that a conflict in a file was not resolved.
const MARK: &str = "<<<<<<< ";
const ROW: f32 = 24.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Sort {
    Conflicts,
    /// A change list, by its place among them.
    List(usize),
    Unversioned,
}

/// Whether a file has a change that a commit takes and a rollback undoes.
fn tracked(change: &Change) -> bool {
    !matches!(change.kind, Kind::Conflict | Kind::Unversioned)
}

/// What the list of changes shows in a row.
#[derive(Clone)]
enum Row {
    Sort(Sort, Rc<Vec<Change>>),
    Change(Sort, Change),
    Stashes(usize),
    Stash(Commit),
    Stashed(Commit, Change),
}

pub(super) struct Committing {
    /// What the next commit gets.
    pub chosen: HashSet<PathBuf>,
    selected: Option<PathBuf>,
    pub folded: HashSet<Sort>,
    pub lists: Lists,
    /// The repository that `lists` is about.
    pub root: PathBuf,
    pub amend: bool,
    pub message: Entity<TextareaState>,
    /// What `amend` put in the field.
    amended: Option<String>,
}

impl Committing {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        Self {
            chosen: HashSet::new(),
            selected: None,
            folded: HashSet::new(),
            lists: Lists::default(),
            root: PathBuf::new(),
            amend: false,
            message: cx.new(|cx| TextareaState::new(window, cx).placeholder("Commit message")),
            amended: None,
        }
    }
}

impl Workspace {
    pub(super) fn show_commit(&mut self, _: &ShowCommit, window: &mut Window, cx: &mut Context<Self>) {
        self.left = Some(Left::Commit);
        if self.committing.chosen.is_empty() {
            let changes = self.vcs.state.changes.iter();
            let active = changes.filter(|change| tracked(change) && self.is_active(self.sort(change)));
            self.committing.chosen = active.map(|change| change.path.clone()).collect();
        }
        self.committing.message.update(cx, |message, cx| message.focus(window, cx));
        cx.notify();
    }

    fn sort(&self, change: &Change) -> Sort {
        match change.kind {
            Kind::Conflict => Sort::Conflicts,
            Kind::Unversioned => Sort::Unversioned,
            _ => Sort::List(self.committing.lists.of(&change.path)),
        }
    }

    fn sort_name(&self, sort: Sort) -> &str {
        match sort {
            Sort::Conflicts => "Merge Conflicts",
            Sort::List(at) => self.committing.lists.names().get(at).map_or("", |name| name),
            Sort::Unversioned => "Unversioned Files",
        }
    }

    fn is_active(&self, sort: Sort) -> bool {
        matches!(sort, Sort::List(_)) && self.sort_name(sort) == self.committing.lists.active
    }

    /// Forgets the choice for files that are no longer changed.
    pub(super) fn keep_chosen(&mut self) {
        let kinds = &self.vcs.kinds;
        self.committing.chosen.retain(|path| kinds.get(path).is_some_and(|kind| *kind != Kind::Conflict));
    }

    pub(super) fn set_amend(&mut self, amend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.committing.amend = amend;
        cx.notify();
        let message = self.committing.message.clone();
        if !amend {
            // What was not written here goes away again.
            if self.committing.amended.take().is_some_and(|old| message.read(cx).value() == old) {
                message.update(cx, |message, cx| message.set_value("", window, cx));
            }
            return;
        }
        if !message.read(cx).value().trim().is_empty() {
            return;
        }
        let Some(repo) = self.vcs.repo.clone() else { return };
        let read = cx.background_spawn(async move { repo.message("HEAD") });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(old) = read.await else { return };
            this.update_in(cx, |this, window, cx| {
                let message = &this.committing.message;
                if this.committing.amend && message.read(cx).value().trim().is_empty() {
                    let old = old.trim_end().to_string();
                    message.update(cx, |message, cx| message.set_value(old.clone(), window, cx));
                    this.committing.amended = Some(old);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn commit(&mut self, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        let warn = |this: &mut Self, title: &str, cx: &mut Context<Self>| {
            this.notify(Notice::new(Group::Git, Level::Warning, title.to_string()), cx);
        };
        let message = self.committing.message.read(cx).value().trim().to_string();
        let state = &self.vcs.state;
        let changes: Vec<Change> =
            state.changes.iter().filter(|c| self.committing.chosen.contains(&c.path)).cloned().collect();
        let (amend, merging) = (self.committing.amend, state.unfinished == Some(Unfinished::Merge));
        if state.changes.iter().any(|change| change.kind == Kind::Conflict) {
            return warn(self, "Resolve the conflicts before you commit", cx);
        }
        if changes.is_empty() && !amend && !merging {
            return warn(self, "Select files to commit", cx);
        }
        if message.is_empty() {
            self.committing.message.update(cx, |message, cx| message.focus(window, cx));
            return warn(self, "Write a commit message first", cx);
        }
        let work = move |repo: &git::Repo| {
            for change in &changes {
                let text = std::fs::read(&change.path).unwrap_or_default();
                if text.split(|byte| *byte == b'\n').any(|line| line.starts_with(MARK.as_bytes())) {
                    let name = change.path.file_name().unwrap_or_default().to_string_lossy();
                    anyhow::bail!("{name} still has a conflict in it");
                }
            }
            repo.commit(&changes, &message, amend)?;
            Ok((changes.len(), message))
        };
        self.git_files(("Committing", "Commit failed"), window, cx, work, move |this, (files, message), window, cx| {
            this.committing.chosen.clear();
            this.committing.amend = false;
            this.committing.amended = None;
            this.committing.message.update(cx, |message, cx| message.set_value("", window, cx));
            let subject = message.lines().next().unwrap_or_default().to_string();
            this.put_label(format!("Committed: {subject}"), cx);
            this.told(format!("{} committed", count(files, "file")), subject, cx);
            if push {
                this.push(&vcs::Push, window, cx);
            }
        });
    }

    /// Puts files back as they were in the last commit, after asking.
    pub(super) fn rollback(&mut self, changes: Vec<Change>, window: &mut Window, cx: &mut Context<Self>) {
        let changes: Vec<_> = changes.into_iter().filter(tracked).collect();
        if changes.is_empty() {
            return;
        }
        let what = match &changes[..] {
            [change] => self.within(&change.path).to_string(),
            _ => count(changes.len(), "file"),
        };
        let question = format!("Roll back {what}?\nWhat was changed since the last commit is lost.");
        self.confirm(PromptLevel::Warning, "Rollback", &question, "Rollback", window, cx, move |this, window, cx| {
            let store = this.versions.store.clone();
            let work = move |repo: &git::Repo| {
                let paths: Vec<_> = changes.iter().map(|change| change.path.clone()).collect();
                if let Some(Err(error)) = store.map(|store| store.keep_files(&paths, "Before the rollback")) {
                    log::warn!("local history: {error:#}");
                }
                repo.rollback(&changes).map(|()| changes.len())
            };
            this.git_files(("Rolling back", "Rollback failed"), window, cx, work, |this, files, _, cx| {
                this.told(format!("Rolled back {}", count(files, "file")), "", cx);
            });
        });
    }

    fn follow_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.committing.chosen.extend(paths.iter().cloned());
        self.git(("Adding", "Nothing was added"), window, cx, move |repo| repo.add(&paths), |_, (), _, _| {});
    }

    /// Ends conflicts with what is in the files now.
    pub(super) fn mark_resolved(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let names = ("Resolving", "The conflict is not resolved");
        self.git_files(names, window, cx, move |repo| repo.resolved(&path), |_, (), _, _| {});
    }

    pub(super) fn resolve(&mut self, path: PathBuf, theirs: bool, window: &mut Window, cx: &mut Context<Self>) {
        let names = ("Resolving", "The conflict is not resolved");
        // A rebase puts our commits on top of theirs, so git has the sides the other way around.
        let theirs = theirs != (self.vcs.state.unfinished == Some(Unfinished::Rebase));
        self.git_files(names, window, cx, move |repo| repo.resolve(&path, theirs), |_, (), _, _| {});
    }

    fn select_change(&mut self, change: Change, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.committing.selected = Some(change.path.clone());
        if open || self.comparing() {
            let source = if change.kind == Kind::Conflict { Source::Merge } else { Source::Now };
            self.show_change(source(change), window, cx);
        }
        cx.notify();
    }

    pub(super) fn render_commit(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let state = &self.vcs.state;
        let title = header().px(px(12.)).text_sm().font_weight(FontWeight::SEMIBOLD).child("Commit");
        let panel = card(cx).child(title);
        if self.vcs.repo.is_none() {
            return panel
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .text_sm()
                        .text_color(quiet)
                        .child("The solution is not under version control")
                        .child(Button::new("create-repository").small().label("Create Git repository").on_click(
                            cx.listener(|this, _, w, cx| {
                                this.create_repository(&vcs::CreateRepository, w, cx);
                            }),
                        )),
                )
                .child(corners());
        }
        let selected = self.committing.selected.clone();
        let current = state.changes.iter().find(|change| Some(&change.path) == selected.as_ref()).cloned();
        let (shown, taken) = (current.clone(), current);
        let chosen = state.changes.iter().filter(|change| self.committing.chosen.contains(&change.path));
        let chosen: Vec<_> = chosen.cloned().collect();
        let bar = div()
            .flex_none()
            .h(px(32.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                button("commit-refresh", icons::REFRESH, "Refresh")
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
            .child(
                button("commit-rollback", icons::REVERT, "Rollback…")
                    .disabled(!taken.as_ref().is_some_and(tracked))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.rollback(taken.clone().into_iter().collect(), window, cx);
                    })),
            )
            .child(
                button("commit-diff", icons::DIFF, "Show diff").disabled(shown.is_none()).on_click(cx.listener(
                    move |this, _, window, cx| {
                        if let Some(change) = shown.clone() {
                            this.select_change(change, true, window, cx);
                        }
                    },
                )),
            )
            .child(
                button("commit-stash", icons::STASH, "Stash selected changes…")
                    .disabled(chosen.is_empty())
                    .on_click(cx.listener(move |this, _, window, cx| this.stash(Some(chosen.clone()), window, cx))),
            )
            .child(
                button("commit-list", icons::ADD, "New changelist…")
                    .on_click(cx.listener(|this, _, window, cx| this.new_list(Vec::new(), window, cx))),
            );
        let unfinished = state.unfinished.map(|what| {
            let name = if what == Unfinished::Merge { "Merge" } else { "Rebase" };
            let ready = !state.changes.iter().any(|change| change.kind == Kind::Conflict);
            div()
                .flex_none()
                .mx(px(8.))
                .mb(px(4.))
                .p(px(8.))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(px(6.))
                .bg(look::FRAME.rgb())
                .text_sm()
                .child(icons::WARNING)
                .child(div().flex_1().child(format!("{name} in progress")))
                .child(
                    Button::new("go-on")
                        .small()
                        .label("Continue")
                        .disabled(!ready)
                        .on_click(cx.listener(move |this, _, w, cx| this.finish(what, false, w, cx))),
                )
                .child(
                    Button::new("give-up")
                        .small()
                        .label("Abort")
                        .on_click(cx.listener(move |this, _, w, cx| this.finish(what, true, w, cx))),
                )
        });
        let ready = self.vcs.doing.is_none();
        let below = div()
            .flex_none()
            .p(px(8.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .border_t_1()
            .border_color(look::FRAME.rgb())
            .text_sm()
            .child(
                Checkbox::new("amend")
                    .label("Amend")
                    .checked(self.committing.amend)
                    .on_click(cx.listener(|this, on: &bool, window, cx| this.set_amend(*on, window, cx))),
            )
            .child(div().h(px(110.)).child(Textarea::new(&self.committing.message).h_full()))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        Button::new("commit")
                            .small()
                            .primary()
                            .label(if self.committing.amend { "Amend Commit" } else { "Commit" })
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, window, cx| this.commit(false, window, cx))),
                    )
                    .child(
                        Button::new("commit-push")
                            .small()
                            .label("Commit and Push…")
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, window, cx| this.commit(true, window, cx))),
                    ),
            );
        panel.child(bar).children(unfinished).child(self.render_changes(cx)).child(below).child(corners())
    }

    fn render_changes(&self, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let mut sorts: BTreeMap<Sort, Vec<Change>> = BTreeMap::new();
        // One list is only there for its files, but of more each is shown.
        let lists = self.committing.lists.names().len();
        sorts.extend((0..lists).filter(|_| lists > 1).map(|at| (Sort::List(at), Vec::new())));
        for change in &self.vcs.state.changes {
            sorts.entry(self.sort(change)).or_default().push(change.clone());
        }
        let stashes = &self.stashes;
        if sorts.is_empty() && stashes.list.is_empty() {
            let text = div().flex_1().flex().items_center().justify_center().text_sm().text_color(quiet);
            return text.child("Nothing has changed").into_any_element();
        }
        let mut rows = Vec::new();
        for (sort, mut changes) in sorts {
            changes.sort_by_key(|c| (c.path.file_name().map(|n| n.to_ascii_lowercase()), c.path.clone()));
            let changes = Rc::new(changes);
            rows.push(Row::Sort(sort, changes.clone()));
            if !self.committing.folded.contains(&sort) {
                rows.extend(changes.iter().map(|change| Row::Change(sort, change.clone())));
            }
        }
        if !stashes.list.is_empty() {
            rows.push(Row::Stashes(stashes.list.len()));
        }
        for stash in stashes.list.iter().filter(|_| stashes.shown) {
            rows.push(Row::Stash(stash.clone()));
            let files = stashes.open.iter().filter(|(id, _)| *id == stash.id).flat_map(|(_, files)| files.iter());
            rows.extend(files.map(|(commit, change)| Row::Stashed(commit.clone(), change.clone())));
        }
        let list = uniform_list(
            "changes",
            rows.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let row = match &rows[i] {
                            Row::Sort(sort, changes) => this.render_sort(*sort, changes, cx).into_any_element(),
                            Row::Change(sort, change) => this.render_changed(i, *sort, change, cx).into_any_element(),
                            Row::Stashes(many) => this.render_stashes(*many, cx).into_any_element(),
                            Row::Stash(stash) => this.render_stash(i, stash, cx).into_any_element(),
                            Row::Stashed(commit, change) => {
                                this.render_stashed(i, commit, change, cx).into_any_element()
                            }
                        };
                        div().w_full().px(px(8.)).child(row)
                    })
                    .collect::<Vec<_>>()
            }),
        );
        list.flex_1().min_h_0().into_any_element()
    }

    fn render_sort(&self, sort: Sort, changes: &Rc<Vec<Change>>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let chosen = changes.iter().filter(|c| self.committing.chosen.contains(&c.path)).count();
        let all = chosen == changes.len() && chosen > 0;
        let name = self.sort_name(sort).to_string();
        let many = self.committing.lists.names().len() > 1;
        let active = many && self.is_active(sort);
        let (this, files) = (cx.entity(), changes.clone());
        let list = matches!(sort, Sort::List(_)).then(|| name.clone());
        let arrow =
            if self.committing.folded.contains(&sort) { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN };
        let choose = {
            let changes = changes.clone();
            cx.listener(move |this, _: &bool, _, cx| {
                for change in &*changes {
                    match all {
                        true => this.committing.chosen.remove(&change.path),
                        false => this.committing.chosen.insert(change.path.clone()),
                    };
                }
                cx.notify();
            })
        };
        div()
            .id(ElementId::Name(format!("sort {sort:?}").into()))
            .h(px(ROW))
            .px(px(4.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .text_sm()
            .whitespace_nowrap()
            .hover(|row| row.bg(cx.theme().list_hover))
            .child(arrow)
            .when(sort != Sort::Conflicts, |row| {
                let some = chosen > 0 && !all;
                row.child(Checkbox::new("all").checked(all).indeterminate(some).on_click(choose))
            })
            .child(div().when(active, |label| label.font_weight(FontWeight::SEMIBOLD)).child(name))
            .child(div().text_color(cx.theme().muted_foreground).child(count(changes.len(), "file")))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.committing.folded.remove(&sort) {
                    this.committing.folded.insert(sort);
                }
                cx.notify();
            }))
            .context_menu(move |menu, _, _| {
                type Act = fn(&mut Workspace, String, Vec<Change>, &mut Window, &mut Context<Workspace>);
                let item = |label: &'static str, act: Act| {
                    let (this, files, name) = (this.clone(), files.clone(), list.clone().unwrap_or_default());
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let (name, files) = (name.clone(), files.to_vec());
                        this.update(cx, |this, cx| act(this, name, files, window, cx))
                    })
                };
                let menu = menu.item(item("New Changelist…", |this, _, _, w, cx| this.new_list(Vec::new(), w, cx)));
                if list.is_none() {
                    return menu;
                }
                menu.item(item("Rename Changelist…", |this, name, _, w, cx| this.rename_list(name, w, cx)))
                    .item(item("Set Active Changelist", |this, name, _, _, cx| {
                        this.change_lists(|lists| lists.active = name, cx);
                    }).disabled(!many || active))
                    .item(item("Delete Changelist", |this, name, _, _, cx| this.delete_list(name, cx)).disabled(!many))
                    .separator()
                    .item(item("Stash Changes…", |this, _, files, w, cx| this.stash(Some(files), w, cx))
                        .disabled(files.is_empty()))
                    .item(item("Rollback…", |this, _, files, w, cx| this.rollback(files, w, cx))
                        .disabled(files.is_empty()))
            })
    }

    fn render_stashes(&self, many: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .id("stashes")
            .h(px(ROW))
            .px(px(4.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .text_sm()
            .hover(|row| row.bg(cx.theme().list_hover))
            .child(if self.stashes.shown { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT })
            .child("Stashes")
            .child(div().text_color(cx.theme().muted_foreground).child(many.to_string()))
            .on_click(cx.listener(|this, _, _, cx| {
                this.stashes.shown ^= true;
                cx.notify();
            }))
    }

    fn render_stash(&self, i: usize, stash: &Commit, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let open = self.stashes.open.as_ref().is_some_and(|(id, _)| *id == stash.id);
        let (this, clicked, stash) = (cx.entity(), stash.clone(), stash.clone());
        div()
            .id(("stash", i))
            .h(px(ROW))
            .pl(px(22.))
            .pr(px(4.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .text_sm()
            .whitespace_nowrap()
            .hover(|row| row.bg(cx.theme().list_hover))
            .child(if open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT })
            .child(div().flex_1().min_w_0().truncate().child(stash.subject.clone()))
            .child(div().text_color(cx.theme().muted_foreground).child(when(stash.time)))
            .on_click(cx.listener(move |this, _, _, cx| this.open_stash(clicked.clone(), cx)))
            .context_menu(move |menu, _, _| {
                let item = |label: &'static str, act: fn(&mut Self, Commit, &mut Window, &mut Context<Self>)| {
                    let (this, stash) = (this.clone(), stash.clone());
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let stash = stash.clone();
                        this.update(cx, |this, cx| act(this, stash, window, cx))
                    })
                };
                menu.item(item("Pop", |this, stash, w, cx| this.unstash(stash, true, w, cx)))
                    .item(item("Apply", |this, stash, w, cx| this.unstash(stash, false, w, cx)))
                    .separator()
                    .item(item("Drop…", |this, stash, w, cx| this.drop_stash(stash, w, cx)))
            })
    }

    /// A file that was put aside, which shows what was done to it.
    fn render_stashed(
        &self,
        i: usize,
        commit: &Commit,
        change: &Change,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let name = change.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let source = Source::Then(commit.clone(), change.clone());
        let shown = self.compare.as_ref().is_some_and(|compare| compare.source == source);
        div()
            .id(("stashed", i))
            .h(px(ROW))
            .pl(px(44.))
            .pr(px(4.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .text_sm()
            .whitespace_nowrap()
            .map(|row| match shown {
                true => row.bg(look::TAB.rgb()),
                false => row.hover(|row| row.bg(cx.theme().list_hover)),
            })
            .child(icons::file(&change.path))
            .child(div().text_color(vcs::color(change.kind)).child(name))
            .on_click(cx.listener(move |this, _, window, cx| this.show_change(source.clone(), window, cx)))
    }

    fn render_changed(&self, i: usize, sort: Sort, change: &Change, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let name = change.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let within = PathBuf::from(self.within(&change.path));
        let folder = within.parent().map(|folder| folder.display().to_string()).unwrap_or_default();
        let selected = self.committing.selected.as_ref() == Some(&change.path);
        let chosen = self.committing.chosen.contains(&change.path);
        let this = cx.entity();
        let on_choose = {
            let path = change.path.clone();
            cx.listener(move |this, on: &bool, _, cx| {
                match *on {
                    true => this.committing.chosen.insert(path.clone()),
                    false => this.committing.chosen.remove(&path),
                };
                cx.notify();
            })
        };
        let clicked = change.clone();
        let change = change.clone();
        let others = self.committing.lists.names().iter().enumerate();
        let others: Vec<_> = others.filter(|(at, _)| Sort::List(*at) != sort).map(|(_, name)| name.clone()).collect();
        div()
            .id(("change", i))
            .h(px(ROW))
            .pl(px(26.))
            .pr(px(4.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .text_sm()
            .whitespace_nowrap()
            .map(|row| match selected {
                true => row.bg(look::TAB.rgb()),
                false => row.hover(|row| row.bg(cx.theme().list_hover)),
            })
            .when(sort != Sort::Conflicts, |row| {
                row.child(Checkbox::new("chosen").checked(chosen).on_click(on_choose))
            })
            .child(icons::file(&change.path))
            .child(
                div().text_color(vcs::color(change.kind)).child(name),
            )
            .child(div().flex_1().min_w_0().truncate().text_color(cx.theme().muted_foreground).child(folder))
            .on_click(cx.listener(move |this, click: &ClickEvent, window, cx| {
                this.select_change(clicked.clone(), click.click_count() == 2, window, cx);
            }))
            .context_menu(move |menu, _, _| {
                let item = |label: &'static str, act: fn(&mut Self, Change, &mut Window, &mut Context<Self>)| {
                    let (this, change) = (this.clone(), change.clone());
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let change = change.clone();
                        this.update(cx, |this, cx| act(this, change, window, cx))
                    })
                };
                let label = if sort == Sort::Conflicts { "Merge…" } else { "Show Diff" };
                let menu = menu.item(item(label, |this, change, w, cx| this.select_change(change, true, w, cx)));
                let menu = menu.item(
                    item("Jump to Source", |this, change, w, cx| this.open_file(&change.path, None, w, cx))
                        .disabled(!change.path.is_file()),
                );
                let menu = menu.separator();
                match sort {
                    Sort::Conflicts => menu
                        .item(item("Accept Yours", |this, change, w, cx| this.resolve(change.path, false, w, cx)))
                        .item(item("Accept Theirs", |this, change, w, cx| this.resolve(change.path, true, w, cx)))
                        .item(item("Mark as Resolved", |this, change, w, cx| this.mark_resolved(change.path, w, cx))),
                    Sort::List(_) => others
                        .iter()
                        .fold(menu, |menu, name| {
                            let (this, path, name) = (this.clone(), change.path.clone(), name.clone());
                            menu.item(PopupMenuItem::new(format!("Move to '{name}'")).on_click(move |_, _, cx| {
                                let (path, name) = (path.clone(), name.clone());
                                this.update(cx, |this, cx| this.move_to_list(vec![path], name, cx));
                            }))
                        })
                        .item(item("Move to New Changelist…", |this, change, w, cx| {
                            this.new_list(vec![change.path], w, cx);
                        }))
                        .separator()
                        .item(item("Stash…", |this, change, w, cx| this.stash(Some(vec![change]), w, cx)))
                        .item(item("Rollback…", |this, change, w, cx| this.rollback(vec![change], w, cx))),
                    Sort::Unversioned => {
                        menu.item(item("Add to Git", |this, change, w, cx| this.follow_files(vec![change.path], w, cx)))
                    }
                }
            })
    }
}
