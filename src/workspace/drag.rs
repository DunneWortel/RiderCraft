//! Dragging tabs: to another place among the others, to another pane, or to
//! the edge of an editor to make a pane there.

use super::*;

/// Where on an editor a tab is let go.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Zone {
    Left,
    Right,
    Top,
    Bottom,
    /// Among the tabs that are there.
    Middle,
}

impl Zone {
    const ALL: [Zone; 5] = [Zone::Left, Zone::Right, Zone::Top, Zone::Bottom, Zone::Middle];

    /// The place of the pane it makes: if it is above or below, and if it
    /// comes after.
    fn split(self) -> Option<(bool, bool)> {
        match self {
            Zone::Left => Some((false, false)),
            Zone::Right => Some((false, true)),
            Zone::Top => Some((true, false)),
            Zone::Bottom => Some((true, true)),
            Zone::Middle => None,
        }
    }

    /// Left, top, width and height, as parts of the editor.
    fn area(self) -> [f32; 4] {
        match self {
            Zone::Left => [0., 0., 0.25, 1.],
            Zone::Right => [0.75, 0., 0.25, 1.],
            Zone::Top => [0.25, 0., 0.5, 0.25],
            Zone::Bottom => [0.25, 0.75, 0.5, 0.25],
            Zone::Middle => [0.25, 0.25, 0.5, 0.5],
        }
    }

    /// What the tab will cover, as parts of the editor.
    fn mark(self) -> [f32; 4] {
        match self {
            Zone::Left => [0., 0., 0.5, 1.],
            Zone::Right => [0.5, 0., 0.5, 1.],
            Zone::Top => [0., 0., 1., 0.5],
            Zone::Bottom => [0., 0.5, 1., 0.5],
            Zone::Middle => [0., 0., 1., 1.],
        }
    }
}

/// Puts an element at a part of what it is in.
fn at<E: Styled>(element: E, [left, top, width, height]: [f32; 4]) -> E {
    element.absolute().left(relative(left)).top(relative(top)).w(relative(width)).h(relative(height))
}

/// The tab that is dragged.
#[derive(Clone)]
pub(super) struct Dragged {
    /// Nothing for the compared change.
    editor: Option<Entity<EditorState>>,
    name: SharedString,
}

/// What hangs at the mouse.
pub(super) struct Held(SharedString);

impl Render for Held {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        chosen_tab(true).px(px(8.)).opacity(0.9).text_color(cx.theme().foreground).child(self.0.clone())
    }
}

/// What hangs at the mouse, for as long as it does.
pub(super) type Holding = Rc<RefCell<Option<WeakEntity<Held>>>>;

impl Workspace {
    /// If a tab is being dragged. Other things are dragged too, such as the
    /// edges of panels.
    fn dragging(&self) -> bool {
        self.split.held.borrow().as_ref().is_some_and(|held| held.upgrade().is_some())
    }

    /// Lets a tab be dragged, and others be dropped at either side of it.
    pub(super) fn draggable(
        &self, tab: Stateful<Div>, index: usize, name: String, cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let editor = self.documents.get(index).map(|document| document.editor.clone());
        let holding = self.split.held.clone();
        let tab = tab.relative().on_drag(Dragged { editor, name: name.into() }, move |tab, _, _, cx| {
            cx.stop_propagation();
            let held = cx.new(|_| Held(tab.name.clone()));
            *holding.borrow_mut() = Some(held.downgrade());
            held
        });
        if !self.dragging() {
            return tab;
        }
        let pane = self.pane(index);
        let next = self.tabs(pane).find(|other| *other > index);
        let side = |part: f32| at(div(), [part, 0., 0.5, 1.]).border_color(look::CHOSEN.rgb());
        tab.child(
            side(0.)
                .drag_over::<Dragged>(|side, _, _, _| side.border_l_2())
                .on_drop(cx.listener(move |this, tab, w, cx| this.drop_tab(tab, pane, Some(index), w, cx))),
        )
        .child(
            side(0.5)
                .drag_over::<Dragged>(|side, _, _, _| side.border_r_2())
                .on_drop(cx.listener(move |this, tab, w, cx| this.drop_tab(tab, pane, next, w, cx))),
        )
    }

    /// The rest of a strip, where a tab comes after the others.
    pub(super) fn render_rest(&self, pane: usize, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.dragging().then(|| {
            div()
                .flex_1()
                .min_w(px(16.))
                .h(px(28.))
                .border_color(look::CHOSEN.rgb())
                .drag_over::<Dragged>(|rest, _, _, _| rest.border_l_2())
                .on_drop(cx.listener(move |this, tab, window, cx| this.drop_tab(tab, pane, None, window, cx)))
        })
    }

    /// The places on an editor that take a tab, over what it shows.
    pub(super) fn render_zones(&self, pane: usize, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.dragging() {
            return None;
        }
        let zones = Zone::ALL.map(|zone| {
            let group = SharedString::from(format!("zone-{pane}-{zone:?}"));
            let named = group.to_string();
            let ([x, y, w, h], [left, top, width, height]) = (zone.area(), zone.mark());
            let mark = at(div(), [(left - x) / w, (top - y) / h, width / w, height / h])
                .group_drag_over::<Dragged>(group.clone(), |mark| mark.bg(look::CHOSEN.rgb().opacity(0.25)));
            at(div(), zone.area())
                .group(group)
                .debug_selector(move || named)
                .on_drop(cx.listener(move |this, tab, window, cx| this.drop_on(tab, pane, zone, window, cx)))
                .child(mark)
        });
        Some(div().absolute().inset_0().occlude().children(zones))
    }

    /// Where a dragged tab is now. It may have been closed.
    fn dragged(&self, tab: &Dragged) -> Option<usize> {
        match &tab.editor {
            Some(editor) => self.documents.iter().position(|document| document.editor == *editor),
            None => self.compare.is_some().then_some(self.documents.len()),
        }
    }

    fn drop_tab(
        &mut self, tab: &Dragged, pane: usize, before: Option<usize>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.dragged(tab) {
            self.put(index, pane, before, window, cx);
        }
    }

    fn drop_on(&mut self, tab: &Dragged, pane: usize, zone: Zone, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.dragged(tab) else { return };
        let here = self.pane(index) == pane;
        match zone.split() {
            // Nothing would be left beside it.
            Some(_) if here && self.neighbour(index).is_none() => {}
            Some((down, after)) => {
                let pane = self.split.divide(pane, down, after);
                self.put(index, pane, None, window, cx);
            }
            None if here => self.activate(index, window, cx),
            None => self.put(index, pane, None, window, cx),
        }
    }
}
