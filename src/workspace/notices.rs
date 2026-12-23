//! Notifications: over the window for a while, and in the list that the bell opens.

use std::{rc::Rc, time::Duration};

use super::*;
use crate::settings::{Appears, Group, Settings};

/// How long a notification stays over the window.
const STAYS: Duration = Duration::from_secs(10);
/// How many the list keeps.
const KEPT: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Level {
    Info,
    Success,
    Warning,
    Error,
}

impl Level {
    fn icon(self) -> icons::Glyph {
        match self {
            Self::Info => icons::INFO,
            Self::Success => icons::SUCCESS,
            Self::Warning => icons::WARNING,
            Self::Error => icons::ERROR,
        }
    }
}

type Act = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

#[derive(Clone)]
pub(super) struct Notice {
    id: usize,
    group: Group,
    level: Level,
    pub title: SharedString,
    pub text: SharedString,
    at: jiff::ZonedDateTime,
    actions: Vec<(&'static str, Act)>,
}

impl Notice {
    pub fn new(group: Group, level: Level, title: impl Into<SharedString>) -> Self {
        let (title, text) = (title.into(), SharedString::default());
        Self { id: 0, group, level, title, text, at: jiff::ZonedDateTime::now(), actions: Vec::new() }
    }

    pub fn text(mut self, text: impl Into<SharedString>) -> Self {
        self.text = text.into();
        self
    }

    pub fn action(
        mut self,
        label: &'static str,
        act: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> Self {
        self.actions.push((label, Rc::new(act)));
        self
    }
}

#[derive(Default)]
pub(super) struct Notices {
    /// The newest first.
    pub list: Vec<Notice>,
    /// Those over the window, by id. The newest last.
    pub balloons: Vec<usize>,
    /// The one the mouse is on, which stays.
    held: Option<usize>,
    pub open: bool,
    pub unread: bool,
    last: usize,
}

impl Notices {
    pub fn forget(&mut self, title: &str) {
        let gone: Vec<_> = self.list.extract_if(.., |notice| notice.title == title).map(|notice| notice.id).collect();
        self.balloons.retain(|id| !gone.contains(id));
    }
}

impl Workspace {
    pub(super) fn notify(&mut self, mut notice: Notice, cx: &mut Context<Self>) {
        let appears = Settings::of(cx).appears(notice.group);
        if appears == Appears::Nowhere {
            return;
        }
        let notices = &mut self.notices;
        notices.last += 1;
        notice.id = notices.last;
        let id = notice.id;
        notices.list.insert(0, notice);
        notices.list.truncate(KEPT);
        notices.unread |= !notices.open;
        // The list shows it already.
        if appears == Appears::Balloon && !notices.open {
            notices.balloons.push(id);
            if notices.balloons.len() > 3 {
                notices.balloons.remove(0);
            }
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(STAYS).await;
                    let held = this.update(cx, |this, cx| {
                        let held = this.notices.held == Some(id);
                        if !held {
                            this.hide_balloon(id, cx);
                        }
                        held
                    });
                    if !matches!(held, Ok(true)) {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn hide_balloon(&mut self, id: usize, cx: &mut Context<Self>) {
        self.notices.balloons.retain(|balloon| *balloon != id);
        self.notices.held.take_if(|held| *held == id);
        cx.notify();
    }

    fn forget_notice(&mut self, id: usize, cx: &mut Context<Self>) {
        self.notices.list.retain(|notice| notice.id != id);
        self.hide_balloon(id, cx);
    }

    pub(super) fn toggle_notices(&mut self, cx: &mut Context<Self>) {
        let notices = &mut self.notices;
        notices.open = !notices.open;
        notices.unread = false;
        notices.balloons.clear();
        notices.held = None;
        cx.notify();
    }

    /// `over` says whether it is over the window, not in the list.
    fn render_notice(&self, notice: &Notice, over: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = notice.id;
        let close = Button::new(("notice-close", id))
            .ghost()
            .size(px(20.))
            .rounded(px(5.))
            .tooltip(if over { "Close" } else { "Remove" })
            .child(icons::CLOSE)
            .on_click(cx.listener(move |this, _, _, cx| match over {
                true => this.hide_balloon(id, cx),
                false => this.forget_notice(id, cx),
            }));
        let actions = notice.actions.iter().enumerate().map(|(ix, (label, act))| {
            let act = act.clone();
            div()
                .id(("notice-action", id * 8 + ix))
                .text_color(rgb(look::LINK))
                .cursor_pointer()
                .hover(|link| link.underline())
                .child(*label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.hide_balloon(id, cx);
                    act(this, window, cx);
                }))
        });
        let time = (!over).then(|| {
            let time = SharedString::from(notice.at.strftime("%H:%M").to_string());
            div().flex_none().text_xs().text_color(cx.theme().muted_foreground).child(time)
        });
        div()
            .id(("notice", id))
            .flex()
            .items_start()
            .gap(px(8.))
            .p(px(12.))
            .text_sm()
            .child(div().flex_none().pt(px(2.)).child(notice.level.icon()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(notice.title.clone()))
                    .when(!notice.text.is_empty(), |body| {
                        let text = notice.text.lines().map(|line| div().child(SharedString::from(line.to_string())));
                        body.child(div().max_h(px(200.)).overflow_hidden().children(text))
                    })
                    .when(!notice.actions.is_empty(), |body| body.child(div().flex().gap(px(12.)).children(actions))),
            )
            .children(time)
            .child(close)
    }

    pub(super) fn render_balloons(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shown = self.notices.balloons.iter();
        let shown = shown.filter_map(|id| self.notices.list.iter().find(|notice| notice.id == *id));
        let shown: Vec<_> = shown
            .map(|notice| {
                let id = notice.id;
                div()
                    .id(("balloon", id))
                    .occlude()
                    .w(px(360.))
                    .rounded(px(8.))
                    .bg(rgb(look::FRAME))
                    .border_1()
                    .border_color(rgb(look::EDGE))
                    .shadow_lg()
                    .on_hover(cx.listener(move |this, on: &bool, _, _| {
                        if *on {
                            this.notices.held = Some(id);
                        } else {
                            this.notices.held.take_if(|held| *held == id);
                        }
                    }))
                    .child(self.render_notice(notice, true, cx))
            })
            .collect();
        div()
            .absolute()
            .right(px(frame::STRIP + 12.))
            .bottom(px(40.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(shown)
    }

    pub(super) fn render_notices(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let empty = self.notices.list.is_empty();
        let rows: Vec<_> = self.notices.list.iter().map(|notice| self.render_notice(notice, false, cx)).collect();
        card(cx)
            .child(
                header()
                    .child(div().flex_1().pl(px(6.)).font_weight(FontWeight::SEMIBOLD).child("Notifications"))
                    .when(!empty, |header| {
                        header.child(button("clear-notices", icons::DELETE, "Clear all").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.notices.list.clear();
                                this.notices.balloons.clear();
                                cx.notify();
                            },
                        )))
                    })
                    .child(
                        button("hide-notices", icons::HIDE, "Hide")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_notices(cx))),
                    ),
            )
            .child(match empty {
                true => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No notifications")
                    .into_any_element(),
                false => div()
                    .id("notices")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .into_any_element(),
            })
            .child(corners())
    }
}
