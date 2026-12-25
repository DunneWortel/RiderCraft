//! The panel with who calls what, or which types come from which.

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    menu::{ContextMenuExt as _, PopupMenuItem},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Panel, Workspace};
use crate::{
    csharp,
    hierarchy::{Hierarchy, Way},
    icons,
};

actions!([CallHierarchy, TypeHierarchy]);

/// The tree that is shown, and what is chosen in it.
pub(super) struct Shown {
    pub tree: Hierarchy,
    pub selected: usize,
    /// Tells it from the ones before, whose answers may still come.
    number: usize,
}

impl Workspace {
    pub(super) fn call_hierarchy(&mut self, _: &CallHierarchy, _: &mut Window, cx: &mut Context<Self>) {
        self.start_hierarchy(self.last_way(Way::Callers), cx);
    }

    pub(super) fn type_hierarchy(&mut self, _: &TypeHierarchy, _: &mut Window, cx: &mut Context<Self>) {
        self.start_hierarchy(self.last_way(Way::Derived), cx);
    }

    /// The way that was looked at last, if it is of the same sort as `usual`.
    fn last_way(&self, usual: Way) -> Way {
        let last = self.hierarchy.as_ref().map(|shown| shown.tree.way);
        last.filter(|way| way.of_types() == usual.of_types()).unwrap_or(usual)
    }

    fn start_hierarchy(&mut self, way: Way, cx: &mut Context<Self>) {
        let Some(place) = self.place(cx) else { return };
        let name = csharp::name_at(&place.text, place.offset);
        let what = if way.of_types() { "type" } else { "method or property" };
        if name.is_empty() {
            return self.set_status(format!("Put the cursor on a {what} first"), cx);
        }
        let answer = place.buffer.hierarchy(way.start(), &place.text, place.offset);
        self._code = cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| match answer.map(|items| Hierarchy::new(way, &items)) {
                Ok(Some(tree)) => this.show_hierarchy(tree, cx),
                Ok(None) => this.set_status(format!("{name} is no {what}"), cx),
                Err(error) => this.set_status(format!("Could not ask about {name}: {error:#}"), cx),
            })
            .ok();
        });
    }

    fn show_hierarchy(&mut self, tree: Hierarchy, cx: &mut Context<Self>) {
        let number = self.hierarchy.as_ref().map_or(0, |shown| shown.number + 1);
        self.hierarchy = Some(Shown { tree, selected: 0, number });
        self.open_branch(0, cx);
        self.set_status("", cx);
        self.show_panel(Panel::Hierarchy, cx);
    }

    /// Shows the tree from the same start again, perhaps the other way.
    pub(super) fn turn_hierarchy(&mut self, way: Way, cx: &mut Context<Self>) {
        self.sync_files(cx);
        if let Some(shown) = &self.hierarchy {
            self.show_hierarchy(shown.tree.again(way), cx);
        }
    }

    /// Opens a node, and asks for what is below it if that is not known.
    pub(super) fn open_branch(&mut self, index: usize, cx: &mut Context<Self>) {
        let client = self.hierarchy.as_ref().and_then(|shown| self.server_for(&shown.tree.nodes[index].path).cloned());
        let (Some(shown), Some(client)) = (&mut self.hierarchy, client) else { return };
        let Some((method, params)) = shown.tree.ask(index) else {
            shown.tree.nodes[index].open = true;
            return cx.notify();
        };
        let number = shown.number;
        let answer = client.request(method, params);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                let Some(shown) = this.hierarchy.as_mut().filter(|shown| shown.number == number) else { return };
                match answer {
                    Ok(answer) => shown.tree.fill(index, &answer),
                    Err(error) => {
                        shown.tree.fail(index);
                        this.set_status(format!("Could not ask the language server: {error:#}"), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn fold_branch(&mut self, index: usize, cx: &mut Context<Self>) {
        match &mut self.hierarchy {
            Some(shown) if shown.tree.nodes[index].open => shown.tree.nodes[index].open = false,
            _ => self.open_branch(index, cx),
        }
        cx.notify();
    }

    /// Goes to a node's call, or to where it is declared.
    fn go_to_node(&mut self, index: usize, declaration: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = &mut self.hierarchy else { return };
        shown.selected = index;
        let node = &shown.tree.nodes[index];
        let (path, at) = if declaration { (node.path.clone(), node.at) } else { shown.tree.go(index) };
        self.open_file(&path, Some(at), window, cx);
    }

    pub(super) fn render_hierarchy_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let now = self.hierarchy.as_ref().map(|shown| shown.tree.way);
        let ways = match now.is_some_and(Way::of_types) {
            true => [("Derived Types", Way::Derived), ("Base Types", Way::Bases)],
            false => [("Callers", Way::Callers), ("Callees", Way::Callees)],
        };
        let ways = ways.map(|(name, way)| {
            Button::new(name)
                .ghost()
                .small()
                .label(name)
                .selected(now == Some(way))
                .disabled(now.is_none())
                .on_click(cx.listener(move |this, _, _, cx| this.turn_hierarchy(way, cx)))
        });
        div().flex().items_center().gap_1().px_2().pb_1().children(ways).child(
            Button::new("hierarchy-again").ghost().small().label("Refresh").disabled(now.is_none()).on_click(
                cx.listener(move |this, _, _, cx| {
                    if let Some(way) = now {
                        this.turn_hierarchy(way, cx);
                    }
                }),
            ),
        )
    }

    pub(super) fn render_hierarchy(&self, cx: &Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let Some(shown) = &self.hierarchy else {
            let text = "Calls and types appear here after Call Hierarchy or Type Hierarchy in the menu of the editor";
            return div().p_3().text_sm().text_color(quiet).child(text).into_any_element();
        };
        let rows: Rc<[_]> = shown.tree.rows().into();
        let this = cx.entity();
        uniform_list("hierarchy", rows.len(), move |range, _, cx| {
            let theme = cx.theme();
            let Some(shown) = &this.read(cx).hierarchy else { return Vec::new() };
            let row = |i: usize| {
                let (index, depth) = rows[i];
                // The tree may have changed since the rows were counted.
                let node = shown.tree.nodes.get(index)?;
                let arrow = if node.open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
                let note = match node.calls.len() {
                    _ if node.waiting => "Reading…".to_string(),
                    _ if node.again => "see above".to_string(),
                    0 | 1 => String::new(),
                    several => format!("{several} calls"),
                };
                let file = node.path.file_name().unwrap_or_default().to_string_lossy();
                let row = node.calls.first().filter(|_| shown.tree.way == Way::Callers).unwrap_or(&node.at);
                let place = format!("{file}:{}", row.line + 1);
                let (for_fold, for_menu, this) = (this.clone(), this.clone(), this.clone());
                let calls = !node.calls.is_empty();
                Some(
                    div()
                        .id(i)
                        .w_full()
                        .debug_selector(|| format!("hierarchy-row-{i}"))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .pl(px(12. + 18. * depth as f32))
                        .pr_3()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .when(shown.selected == index, |line| line.bg(theme.list_active))
                        .hover(|line| line.bg(theme.list_hover))
                        .child(
                            div()
                                .id("fold")
                                .debug_selector(|| format!("hierarchy-fold-{i}"))
                                .flex_none()
                                .size(px(16.))
                                .when(node.opens(), |place| {
                                    place.child(arrow).on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        for_fold.update(cx, |this, cx| this.fold_branch(index, cx));
                                    })
                                }),
                        )
                        .child(icon(node.kind))
                        .child(node.name.clone())
                        .child(div().text_color(quiet).child(node.detail.clone()))
                        .child(div().text_color(quiet).child(place))
                        .child(div().text_color(quiet).child(note))
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| this.go_to_node(index, false, window, cx));
                        })
                        .context_menu(move |menu, _, _| {
                            let item = |label, declaration| {
                                let this = for_menu.clone();
                                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                    this.update(cx, |this, cx| this.go_to_node(index, declaration, window, cx));
                                })
                            };
                            menu.when(calls, |menu| menu.item(item("Go to Call", false)))
                                .item(item("Go to Declaration", true))
                        })
                        .into_any_element(),
                )
            };
            range.filter_map(row).collect()
        })
        .size_full()
        .text_sm()
        .into_any_element()
    }
}

/// What stands for a kind of symbol, by the protocol's numbers.
fn icon(kind: u64) -> icons::Glyph {
    match kind {
        2 | 3 => icons::NAMESPACE,
        5 | 10 | 11 | 23 => icons::CLASS,
        7 | 8 | 13 | 14 | 24 => icons::PROPERTY,
        _ => icons::METHOD,
    }
}
