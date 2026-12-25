//! The log of commits, with its graph, and what each of them changed.

use gpui_kit::component::{
    input::{Input, InputState},
    menu::{ContextMenuExt as _, PopupMenu},
};

use super::{
    compare::{Source, short},
    vcs::{self, count},
    *,
};
use crate::git::{Branch, Change, Commit, Lanes, Place};

actions!([ShowLog]);

/// How many commits are read at a time.
const PAGE: usize = 1000;
const ROW: f32 = 24.;
const LANE: f32 = 14.;
/// Further lanes are not drawn, to leave room for the text.
const LANES: usize = 12;
const COLORS: [u32; 7] = [0x548af7, 0x57965c, 0xc77dbb, 0xd6ae58, 0x24a394, 0xdb5c5c, 0x955ae0];

pub(super) struct Log {
    /// Without a branch, all of them.
    of: Option<Branch>,
    pub commits: Rc<Vec<Commit>>,
    lanes: Rc<Vec<Lanes>>,
    limit: usize,
    filter: Entity<InputState>,
    pub selected: Option<String>,
    /// The selected commit, which may be older than those in the list.
    commit: Option<Commit>,
    /// What the selected commit changed, and its whole message.
    pub detail: Option<(Vec<Change>, String)>,
    file: Option<PathBuf>,
    scroll: UniformListScrollHandle,
    _read: gpui_kit::Task<()>,
    _detail: gpui_kit::Task<()>,
    _typed: Subscription,
}

impl Log {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Text, author or hash"));
        Self {
            of: None,
            commits: Rc::default(),
            lanes: Rc::default(),
            limit: PAGE,
            selected: None,
            commit: None,
            detail: None,
            file: None,
            scroll: UniformListScrollHandle::new(),
            _read: gpui_kit::Task::ready(()),
            _detail: gpui_kit::Task::ready(()),
            _typed: cx.observe(&filter, |_, _, cx| cx.notify()),
            filter,
        }
    }

    pub fn clear(&mut self) {
        (self.of, self.selected, self.detail, self.file) = (None, None, None, None);
        self.commit = None;
        (self.commits, self.lanes, self.limit) = (Rc::default(), Rc::default(), PAGE);
    }
}

fn color(lane: usize) -> Rgba {
    rgb(COLORS[lane % COLORS.len()])
}

pub(super) fn day(time: i64) -> String {
    let Ok(time) = jiff::Timestamp::from_second(time) else { return String::new() };
    time.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d").to_string()
}

/// When something was, as short as can be.
pub(super) fn when(time: i64) -> String {
    let Ok(time) = jiff::Timestamp::from_second(time) else { return String::new() };
    let (time, now) = (time.to_zoned_datetime(jiff::tz::TimeZone::system()), jiff::ZonedDateTime::now());
    if time.date() == now.date() {
        return time.strftime("Today %H:%M").to_string();
    }
    match now.date().yesterday() {
        Ok(day) if day == time.date() => time.strftime("Yesterday %H:%M").to_string(),
        _ => time.strftime("%Y-%m-%d %H:%M").to_string(),
    }
}

impl Workspace {
    pub(super) fn show_log(&mut self, _: &ShowLog, window: &mut Window, cx: &mut Context<Self>) {
        let of = self.log.of.clone();
        self.show_log_of(of, window, cx);
    }

    pub(super) fn show_log_of(&mut self, of: Option<Branch>, _: &mut Window, cx: &mut Context<Self>) {
        if self.log.of != of {
            self.log.of = of;
            self.log.limit = PAGE;
        }
        self.show_panel(Panel::Git, cx);
        self.read_log(cx);
    }

    pub(super) fn read_log(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.vcs.repo.clone() else { return self.log.clear() };
        // The branch may have been deleted.
        if self.log.of.as_ref().is_some_and(|of| !self.vcs.branches.iter().any(|b| b.full() == of.full())) {
            self.log.of = None;
        }
        let (of, limit) = (self.log.of.as_ref().map(Branch::full), self.log.limit);
        let read = cx.background_spawn(async move {
            let commits = repo.log(of.as_deref(), limit)?;
            let lanes = git::lanes(&commits);
            anyhow::Ok((commits, lanes))
        });
        self.log._read = cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |this, cx| {
                match read {
                    Ok((commits, lanes)) => {
                        this.log.commits = Rc::new(commits);
                        this.log.lanes = Rc::new(lanes);
                    }
                    // Nothing was committed yet.
                    Err(_) if this.vcs.state.head.is_none() => this.log.clear(),
                    Err(error) => log::warn!("git log: {error:#}"),
                }
                cx.notify();
            })
            .ok();
        });
    }

    pub(super) fn select_commit(&mut self, commit: Commit, cx: &mut Context<Self>) {
        let Some(repo) = self.vcs.repo.clone() else { return };
        if self.log.selected.as_ref() == Some(&commit.id) {
            return;
        }
        self.log.selected = Some(commit.id.clone());
        self.log.commit = Some(commit.clone());
        (self.log.detail, self.log.file) = (None, None);
        cx.notify();
        let read = cx.background_spawn(async move { anyhow::Ok((repo.changes(&commit)?, repo.message(&commit.id)?)) });
        self.log._detail = cx.spawn(async move |this, cx| {
            let detail = read.await;
            this.update(cx, |this, cx| {
                match detail {
                    Ok(detail) => this.log.detail = Some(detail),
                    Err(error) => this.set_status(format!("{error:#}"), cx),
                }
                cx.notify();
            })
            .ok();
        });
    }

    /// Opens the log at a commit, whichever branch it is on.
    pub(super) fn show_in_log(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.vcs.repo.clone() else { return };
        self.show_log_of(None, window, cx);
        let read = cx.background_spawn(async move { repo.log(Some(&id), 1) });
        cx.spawn(async move |this, cx| {
            let Ok(Some(commit)) = read.await.map(|mut commits| commits.pop()) else { return };
            this.update(cx, |this, cx| {
                if let Some(at) = this.log.commits.iter().position(|other| other.id == commit.id) {
                    this.log.scroll.scroll_to_item(at, ScrollStrategy::Center);
                }
                this.select_commit(commit, cx);
            })
            .ok();
        })
        .detach();
    }

    fn check_out_commit(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let work = move |repo: &git::Repo| repo.check_out_commit(&id).map(|()| id);
        self.git_files(("Checking out", "Checkout failed"), window, cx, work, |this, id, _, cx| {
            this.told(format!("Checked out {}", short(&id)), "No branch is checked out now.", cx);
        });
    }

    /// The branches at the left of the log.
    fn render_log_branches(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let mut rows: Vec<(SharedString, Option<Option<Branch>>)> = vec![("All branches".into(), Some(None))];
        for (place, title) in [(Place::Local, "Local"), (Place::Remote, "Remote"), (Place::Tag, "Tags")] {
            let mut of = self.vcs.branches.iter().filter(|branch| branch.place == place).peekable();
            if of.peek().is_some() {
                rows.push((title.into(), None));
                rows.extend(of.map(|branch| (branch.name.clone().into(), Some(Some(branch.clone())))));
            }
        }
        let list = uniform_list(
            "log-branches",
            rows.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let row = |i: usize| {
                    let (name, of) = rows[i].clone();
                    let row = div().id(i).h(px(ROW)).px(px(8.)).flex().items_center().gap(px(6.));
                    let row = row.rounded(px(5.)).whitespace_nowrap();
                    let Some(of) = of else { return row.text_color(quiet).child(name) };
                    let chosen = this.log.of.as_ref().map(Branch::full) == of.as_ref().map(Branch::full);
                    let current = of.as_ref().is_some_and(|branch| branch.current);
                    row.map(|row| match chosen {
                        true => row.bg(look::TAB.rgb()),
                        false => row.hover(|row| row.bg(cx.theme().list_hover)),
                    })
                    .when_some(of.as_ref(), |row, branch| {
                        let icon = vcs::icon(branch.place, branch.current);
                        row.pl(px(18.)).child(icon)
                    })
                    .when(current, |row| row.font_weight(FontWeight::SEMIBOLD))
                    .child(div().min_w_0().truncate().child(name))
                    .on_click(cx.listener(move |this, click: &ClickEvent, window, cx| match &of {
                        Some(branch) if click.click_count() == 2 && !branch.current => {
                            this.check_out(branch.clone(), window, cx);
                        }
                        _ => this.show_log_of(of.clone(), window, cx),
                    }))
                };
                range.map(|i| div().w_full().px(px(4.)).child(row(i))).collect::<Vec<_>>()
            }),
        );
        div()
            .flex_none()
            .w(px(200.))
            .h_full()
            .py(px(4.))
            .border_r_1()
            .border_color(look::FRAME.rgb())
            .child(list.size_full())
    }

    pub(super) fn render_log(&self, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        if self.vcs.repo.is_none() {
            let text = div().size_full().flex().items_center().justify_center().text_sm().text_color(quiet);
            return text.child("The solution is not under version control").into_any_element();
        }
        let typed = self.log.filter.read(cx).value().trim().to_lowercase();
        let (commits, lanes) = (self.log.commits.clone(), self.log.lanes.clone());
        let fits = |commit: &Commit| {
            commit.subject.to_lowercase().contains(&typed)
                || commit.author.to_lowercase().contains(&typed)
                || commit.id.starts_with(&typed)
        };
        let all = typed.is_empty();
        let found: Vec<usize> = (0..commits.len()).filter(|i| all || fits(&commits[*i])).collect();
        let more = commits.len() >= self.log.limit;
        let amount = found.len() + more as usize;
        let list = uniform_list(
            "log",
            amount,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let row = |i: usize| match found.get(i) {
                    Some(&at) => {
                        let lanes = all.then(|| lanes[at].clone());
                        this.render_commit_row(i, &commits[at], lanes, cx).into_any_element()
                    }
                    None => div()
                        .id("more")
                        .h(px(ROW))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .text_color(look::LINK.rgb())
                        .cursor_pointer()
                        .child("Show more commits")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.log.limit += PAGE;
                            this.read_log(cx);
                        }))
                        .into_any_element(),
                };
                range.map(row).collect::<Vec<_>>()
            }),
        );
        let bar = div()
            .flex_none()
            .h(px(34.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(4.))
            .child(div().w(px(260.)).child(Input::new(&self.log.filter).small().prefix(icons::SEARCH)))
            .child(div().flex_1())
            .child(
                button("log-fetch", icons::FETCH, "Fetch")
                    .on_click(cx.listener(|this, _, window, cx| this.fetch(&vcs::Fetch, window, cx))),
            )
            .child(
                button("log-refresh", icons::REFRESH, "Refresh").on_click(cx.listener(|this, _, _, cx| {
                    this.reread_git(cx);
                    this.read_log(cx);
                })),
            );
        let empty = amount == 0;
        let list = match empty {
            true => div().flex_1().p(px(14.)).text_color(quiet).child("No commits").into_any_element(),
            false => list.track_scroll(&self.log.scroll).flex_1().min_h_0().into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .text_sm()
            .child(self.render_log_branches(cx))
            .child(div().flex_1().min_w_0().h_full().flex().flex_col().child(bar).child(list))
            .child(self.render_commit_detail(cx))
            .into_any_element()
    }

    fn render_commit_row(
        &self,
        i: usize,
        commit: &Commit,
        lanes: Option<Lanes>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let selected = self.log.selected.as_ref() == Some(&commit.id);
        let refs = commit.refs.iter().map(|(place, name, current)| {
            let icon = vcs::icon(*place, *current);
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.))
                .text_xs()
                .text_color(look::STATUS.rgb())
                .when(*current, |name| name.font_weight(FontWeight::SEMIBOLD).text_color(cx.theme().foreground))
                .child(icon)
                .child(name.clone())
        });
        let refs: Vec<_> = refs.collect();
        let (this, menu_of, clicked) = (cx.entity(), commit.clone(), commit.clone());
        div()
            .id(("commit", i))
            .w_full()
            .h(px(ROW))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .whitespace_nowrap()
            .map(|row| match selected {
                true => row.bg(look::TAB.rgb()),
                false => row.hover(|row| row.bg(cx.theme().list_hover)),
            })
            .children(lanes.map(graph))
            .child(div().flex_1().min_w_0().truncate().child(commit.subject.clone()))
            .children(refs)
            .child(div().flex_none().w(px(130.)).truncate().child(commit.author.clone()))
            .child(div().flex_none().w(px(120.)).truncate().child(when(commit.time)))
            .on_click(cx.listener(move |this, _, _, cx| this.select_commit(clicked.clone(), cx)))
            .context_menu(move |menu: PopupMenu, _, _| {
                let item = |label: &'static str, act: fn(&mut Self, Commit, &mut Window, &mut Context<Self>)| {
                    let (this, commit) = (this.clone(), menu_of.clone());
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let commit = commit.clone();
                        this.update(cx, |this, cx| act(this, commit, window, cx))
                    })
                };
                menu.item(item("Copy Revision Number", |_, commit, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(commit.id));
                }))
                .separator()
                .item(item("Checkout Revision", |this, commit, w, cx| this.check_out_commit(commit.id, w, cx)))
                .item(item("New Branch…", |this, commit, w, cx| {
                    let name = short(&commit.id).to_string();
                    this.branch_from(commit.id, &name, w, cx);
                }))
                .item(item("New Tag…", |this, commit, w, cx| this.tag_at(commit.id, w, cx)))
            })
    }

    /// What the selected commit changed, and what it says.
    fn render_commit_detail(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let panel = div().flex_none().w(px(340.)).h_full().border_l_1().border_color(look::FRAME.rgb()).flex().flex_col();
        let Some(commit) = self.log.commit.clone() else {
            let text = div().flex_1().flex().items_center().justify_center().text_color(quiet);
            return panel.child(text.child("Select a commit to see its changes"));
        };
        let Some((changes, message)) = &self.log.detail else { return panel };
        let files = changes.iter().enumerate().map(|(i, change)| {
            let name = change.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let within = PathBuf::from(self.within(&change.path));
            let folder = within.parent().map(|folder| folder.display().to_string()).unwrap_or_default();
            let (commit, change) = (commit.clone(), change.clone());
            div()
                .id(("changed", i))
                .h(px(ROW))
                .flex_none()
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(6.))
                .whitespace_nowrap()
                .map(|row| match self.log.file.as_ref() == Some(&change.path) {
                    true => row.bg(look::TAB.rgb()),
                    false => row.hover(|row| row.bg(cx.theme().list_hover)),
                })
                .child(icons::file(&change.path))
                .child(div().text_color(vcs::color(change.kind)).child(name))
                .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(folder))
                .on_click(cx.listener(move |this, click: &ClickEvent, window, cx| {
                    this.log.file = Some(change.path.clone());
                    if click.click_count() == 2 || this.comparing() {
                        this.show_change(Source::Then(commit.clone(), change.clone()), window, cx);
                    }
                    cx.notify();
                }))
        });
        let files: Vec<_> = files.collect();
        let who = format!("{} {} <{}>", short(&commit.id), commit.author, commit.email);
        panel
            .child(
                div()
                    .id("commit-files")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .py(px(4.))
                    .flex()
                    .flex_col()
                    .child(div().px(px(10.)).pb(px(2.)).text_color(quiet).child(count(files.len(), "file")))
                    .children(files),
            )
            .child(
                div()
                    .id("commit-message")
                    .flex_none()
                    .max_h(px(130.))
                    .overflow_y_scroll()
                    .p(px(10.))
                    .border_t_1()
                    .border_color(look::FRAME.rgb())
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(message.trim().to_string())
                    .child(div().text_xs().text_color(quiet).child(who))
                    .child(div().text_xs().text_color(quiet).child(when(commit.time))),
            )
    }
}

/// A commit's dot, with the lines that lead to it and past it.
fn graph(lanes: Lanes) -> impl IntoElement {
    let widest = lanes.links.iter().flat_map(|link| [link.top, link.bottom]).flatten().chain([lanes.at]).max();
    let wide = (widest.unwrap_or(0) + 1).min(LANES);
    let paint = move |area: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
        let x = |lane: usize| area.left() + px((lane as f32 + 0.5) * LANE);
        let (top, middle, bottom) = (area.top(), area.center().y, area.bottom());
        window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
            for link in &lanes.links {
                let (from, to, lane) = match (link.top, link.bottom) {
                    (Some(up), Some(down)) => (point(x(up), top), point(x(down), bottom), down),
                    (Some(up), None) => (point(x(up), top), point(x(lanes.at), middle), up),
                    (None, Some(down)) => (point(x(lanes.at), middle), point(x(down), bottom), down),
                    (None, None) => continue,
                };
                let mut path = PathBuilder::stroke(px(1.5));
                path.move_to(from);
                path.line_to(to);
                if let Ok(path) = path.build() {
                    window.paint_path(path, color(lane));
                }
            }
            let dot = Bounds::centered_at(point(x(lanes.at), middle), gpui_kit::size(px(8.), px(8.)));
            window.paint_quad(fill(dot, color(lanes.at)).corner_radii(px(4.)));
        });
    };
    canvas(|_, _, _| (), paint).flex_none().w(px(wide as f32 * LANE)).h_full()
}
