//! The panel where changes are looked through and committed.

use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Textarea, TextareaState},
    menu::ContextMenuExt as _,
};

use super::{compare::Source, vcs::{self, count}, *};
use crate::git::{Change, Kind, Unfinished};

actions!([ShowCommit]);

/// What tells that a conflict in a file was not resolved.
const MARK: &str = "<<<<<<< ";
const ROW: f32 = 24.;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Sort {
    Conflicts,
    Changes,
    Unversioned,
}

impl Sort {
    fn of(change: &Change) -> Self {
        match change.kind {
            Kind::Conflict => Self::Conflicts,
            Kind::Unversioned => Self::Unversioned,
            _ => Self::Changes,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Conflicts => "Merge Conflicts",
            Self::Changes => "Changes",
            Self::Unversioned => "Unversioned Files",
        }
    }
}

pub(super) struct Committing {
    /// What the next commit gets.
    pub chosen: HashSet<PathBuf>,
    selected: Option<PathBuf>,
    folded: HashSet<Sort>,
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
            let known = self.vcs.state.changes.iter().filter(|change| Sort::of(change) == Sort::Changes);
            self.committing.chosen = known.map(|change| change.path.clone()).collect();
        }
        self.committing.message.update(cx, |message, cx| message.focus(window, cx));
        cx.notify();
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
            this.told(format!("{} committed", count(files, "file")), subject, cx);
            if push {
                this.push(&vcs::Push, window, cx);
            }
        });
    }

    /// Puts files back as they were in the last commit, after asking.
    pub(super) fn rollback(&mut self, changes: Vec<Change>, window: &mut Window, cx: &mut Context<Self>) {
        let changes: Vec<_> = changes.into_iter().filter(|c| Sort::of(c) == Sort::Changes).collect();
        if changes.is_empty() {
            return;
        }
        let question = match &changes[..] {
            [change] => format!("Roll back {}?", self.within(&change.path)),
            _ => format!("Roll back {}?", count(changes.len(), "file")),
        };
        let detail = "What was changed since the last commit is lost.";
        self.confirm(&question, detail, "Rollback", window, cx, move |this, window, cx| {
            let work = move |repo: &git::Repo| repo.rollback(&changes).map(|()| changes.len());
            this.git_files(("Rolling back", "Rollback failed"), window, cx, work, |this, files, _, cx| {
                this.told(format!("Rolled back {}", count(files, "file")), "", cx);
            });
        });
    }

    fn follow_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.committing.chosen.extend(paths.iter().cloned());
        self.git(("Adding", "Nothing was added"), window, cx, move |repo| repo.add(&paths), |_, (), _, _| {});
    }

    fn resolve(&mut self, path: PathBuf, theirs: bool, window: &mut Window, cx: &mut Context<Self>) {
        let names = ("Resolving", "The conflict is not resolved");
        // A rebase puts our commits on top of theirs, so git has the sides the other way around.
        let theirs = theirs != (self.vcs.state.unfinished == Some(Unfinished::Rebase));
        self.git_files(names, window, cx, move |repo| repo.resolve(&path, theirs), |_, (), _, _| {});
    }

    fn select_change(&mut self, change: Change, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.committing.selected = Some(change.path.clone());
        if open || self.comparing() {
            self.show_change(Source::Now(change), window, cx);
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
                    .disabled(taken.as_ref().is_none_or(|change| Sort::of(change) != Sort::Changes))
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
                .bg(rgb(look::FRAME))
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
            .border_color(rgb(look::FRAME))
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
        let mut sorts: BTreeMap<u8, (Sort, Vec<Change>)> = BTreeMap::new();
        for change in &self.vcs.state.changes {
            let sort = Sort::of(change);
            sorts.entry(sort as u8).or_insert_with(|| (sort, Vec::new())).1.push(change.clone());
        }
        if sorts.is_empty() {
            let text = div().flex_1().flex().items_center().justify_center().text_sm().text_color(quiet);
            return text.child("Nothing has changed").into_any_element();
        }
        // Each row is a group, or one of its files.
        let mut rows: Vec<(Sort, Rc<Vec<Change>>, Option<usize>)> = Vec::new();
        for (sort, mut changes) in sorts.into_values() {
            changes.sort_by_key(|c| (c.path.file_name().map(|n| n.to_ascii_lowercase()), c.path.clone()));
            let changes = Rc::new(changes);
            rows.push((sort, changes.clone(), None));
            if !self.committing.folded.contains(&sort) {
                rows.extend((0..changes.len()).map(|i| (sort, changes.clone(), Some(i))));
            }
        }
        let list = uniform_list(
            "changes",
            rows.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let (sort, changes, at) = &rows[i];
                        let row = match at {
                            None => this.render_sort(*sort, changes, cx).into_any_element(),
                            Some(at) => this.render_changed(i, *sort, &changes[*at], cx).into_any_element(),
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
        let all = chosen == changes.len();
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
            .id(sort.name())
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
            .child(sort.name())
            .child(div().text_color(cx.theme().muted_foreground).child(count(changes.len(), "file")))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.committing.folded.remove(&sort) {
                    this.committing.folded.insert(sort);
                }
                cx.notify();
            }))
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
                true => row.bg(rgb(look::TAB)),
                false => row.hover(|row| row.bg(cx.theme().list_hover)),
            })
            .when(sort != Sort::Conflicts, |row| {
                row.child(Checkbox::new("chosen").checked(chosen).on_click(on_choose))
            })
            .child(icons::file(&change.path))
            .child(
                div()
                    .text_color(vcs::color(change.kind))
                    .when(change.kind == Kind::Deleted, |name| name.line_through())
                    .child(name),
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
                let menu = menu.item(item("Show Diff", |this, change, w, cx| this.select_change(change, true, w, cx)));
                let menu = menu.item(
                    item("Jump to Source", |this, change, w, cx| this.open_file(&change.path, None, w, cx))
                        .disabled(!change.path.is_file()),
                );
                let menu = menu.separator();
                match sort {
                    Sort::Conflicts => menu
                        .item(item("Accept Yours", |this, change, w, cx| this.resolve(change.path, false, w, cx)))
                        .item(item("Accept Theirs", |this, change, w, cx| this.resolve(change.path, true, w, cx)))
                        .item(item("Mark as Resolved", |this, change, w, cx| {
                            this.follow_files(vec![change.path], w, cx);
                        })),
                    Sort::Changes => {
                        menu.item(item("Rollback…", |this, change, w, cx| this.rollback(vec![change], w, cx)))
                    }
                    Sort::Unversioned => {
                        menu.item(item("Add to Git", |this, change, w, cx| this.follow_files(vec![change.path], w, cx)))
                    }
                }
            })
    }
}
