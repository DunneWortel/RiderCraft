//! The tabs of open files, in one pane or in many beside each other. A file
//! can be open in several panes, in editors that follow each other.

use gpui_kit::component::{
    menu::{ContextMenuExt as _, PopupMenu},
    resizable::ResizableState,
};
use lsp_types::{Range as Span, TextEdit};
use ropey::Rope;

use super::*;
use crate::panes::Panes;

actions!([
    SplitRight, SplitDown, SplitAndMoveRight, SplitAndMoveDown, OpenInOppositeGroup, MoveToOppositeGroup,
    ChangeSplitterOrientation, Unsplit, UnsplitAll, NextSplitter, PreviousSplitter, CloseOtherTabs, CloseAllTabs
]);

/// Where the panes are, and what is in them.
#[derive(Default)]
pub(super) struct Split {
    pub(super) panes: Panes,
    /// The number of the last pane that was made.
    last: usize,
    /// What the panes without the cursor show. Without this it is the
    /// compared change, or the last file.
    fronts: HashMap<usize, Entity<EditorState>>,
    /// The pane with the compared change.
    compared: usize,
    scrolls: RefCell<HashMap<usize, ScrollHandle>>,
    /// How much of each split its parts have.
    sizes: RefCell<HashMap<usize, Entity<ResizableState>>>,
    /// The tab that hangs at the mouse.
    pub(super) held: drag::Holding,
}

impl Split {
    /// An editor took the place of another.
    pub(super) fn moved(&mut self, old: &Entity<EditorState>, new: &Entity<EditorState>) {
        self.fronts.values_mut().filter(|front| *front == old).for_each(|front| *front = new.clone());
    }

    /// Makes a pane beside another.
    pub(super) fn divide(&mut self, pane: usize, down: bool, after: bool) -> usize {
        self.last += 1;
        self.panes.split(pane, self.last, down, after);
        self.last
    }

    fn scroll(&self, pane: usize) -> ScrollHandle {
        self.scrolls.borrow_mut().entry(pane).or_default().clone()
    }

    fn sizes(&self, split: usize, cx: &mut App) -> Entity<ResizableState> {
        self.sizes.borrow_mut().entry(split).or_insert_with(|| cx.new(|_| ResizableState::default())).clone()
    }
}

/// What turns `old` into `new`, as a single edit.
fn difference(old: &Rope, new: &Rope) -> Option<TextEdit> {
    if old == new {
        return None;
    }
    let (before, after) = (old.to_string(), new.to_string());
    let same = |(a, b): &(char, char)| a == b;
    let start: usize = before.chars().zip(after.chars()).take_while(same).map(|(c, _)| c.len_utf8()).sum();
    let ends = before[start..].chars().rev().zip(after[start..].chars().rev());
    let end: usize = ends.take_while(same).map(|(c, _)| c.len_utf8()).sum();
    let range = Span::new(old.offset_to_position(start), old.offset_to_position(before.len() - end));
    Some(TextEdit { range, new_text: after[start..after.len() - end].to_string() })
}

impl Workspace {
    /// The pane that a tab is in. The compared change comes after the files.
    pub(super) fn pane(&self, index: usize) -> usize {
        match self.documents.get(index) {
            Some(document) => document.pane,
            None if self.compare.is_some() && self.split.panes.has(self.split.compared) => self.split.compared,
            None => self.split.panes.first(),
        }
    }

    pub(super) fn is_split(&self) -> bool {
        self.split.panes.is_split()
    }

    /// The tabs of a pane, in order.
    pub(super) fn tabs(&self, pane: usize) -> impl DoubleEndedIterator<Item = usize> + '_ {
        let all = self.documents.len() + self.compare.is_some() as usize;
        (0..all).filter(move |index| self.pane(*index) == pane)
    }

    /// The tab that a pane shows.
    pub(super) fn front(&self, pane: usize) -> Option<usize> {
        let mut tabs = self.tabs(pane);
        if tabs.any(|index| index == self.active) {
            return Some(self.active);
        }
        let front = self.split.fronts.get(&pane).and_then(|editor| {
            self.documents.iter().position(|document| document.editor == *editor && document.pane == pane)
        });
        front.or_else(|| self.tabs(pane).next_back())
    }

    /// The tabs that can be seen.
    pub(super) fn fronts(&self) -> impl Iterator<Item = usize> + '_ {
        self.split.panes.all().into_iter().filter_map(|pane| self.front(pane))
    }

    /// Where the compared change opens: beside what has the cursor.
    pub(super) fn compare_here(&mut self) {
        self.split.compared = self.pane(self.active);
    }

    /// Where a file is open, with the pane of the cursor first.
    pub(super) fn open_at(&self, path: &Path) -> Option<usize> {
        let of = |index: &usize| self.documents[*index].path == path;
        let pane = self.pane(self.active);
        let mut open = (0..self.documents.len()).filter(of);
        open.clone().find(|index| *index == self.active || self.pane(*index) == pane).or_else(|| open.next())
    }

    /// The tab of a file in a pane.
    fn open_in(&self, path: &Path, pane: usize) -> Option<usize> {
        self.all_at(path).into_iter().find(|index| self.pane(*index) == pane)
    }

    /// All tabs of a file.
    pub(super) fn all_at(&self, path: &Path) -> Vec<usize> {
        (0..self.documents.len()).filter(|index| self.documents[*index].path == path).collect()
    }

    /// Remembers what a pane shows once the cursor is elsewhere.
    fn set_front(&mut self, pane: usize, index: Option<usize>) {
        let editor = index.and_then(|index| self.documents.get(index)).map(|document| document.editor.clone());
        match editor {
            Some(editor) => self.split.fronts.insert(pane, editor),
            None => self.split.fronts.remove(&pane),
        };
    }

    /// Makes a tab the one that commands are about.
    pub(super) fn turn_to(&mut self, index: usize) {
        let pane = self.pane(self.active);
        if self.pane(index) != pane {
            self.set_front(pane, Some(self.active));
        }
        self.active = index;
    }

    pub(super) fn show_tab(&self, index: usize) {
        let pane = self.pane(index);
        let place = self.tabs(pane).take_while(|other| *other < index).count();
        self.split.scroll(pane).scroll_to_item(place);
    }

    /// The tab that takes the place of one in the same pane.
    pub(super) fn neighbour(&self, index: usize) -> Option<usize> {
        let tabs = || self.tabs(self.pane(index));
        tabs().find(|other| *other > index).or_else(|| tabs().rev().find(|other| *other < index))
    }

    /// Chooses what is shown before a tab goes away. Gives the active tab as
    /// it is counted afterwards.
    pub(super) fn leave(&mut self, index: usize) -> usize {
        let (pane, next) = (self.pane(index), self.neighbour(index));
        let active = match index == self.active {
            true => {
                let beside = self.split.panes.opposite(pane);
                next.or_else(|| self.front(beside?)).unwrap_or_default()
            }
            false => self.active,
        };
        if index != self.active && self.front(pane) == Some(index) {
            self.set_front(pane, next);
        }
        if active > index { active - 1 } else { active }
    }

    /// Panes with nothing left go away.
    pub(super) fn settle(&mut self) {
        for pane in self.split.panes.all() {
            if self.tabs(pane).next().is_none() {
                self.split.panes.remove(pane);
            }
        }
        let Split { panes, fronts, scrolls, sizes, .. } = &mut self.split;
        fronts.retain(|pane, editor| {
            panes.has(*pane) && self.documents.iter().any(|d| d.pane == *pane && d.editor == *editor)
        });
        scrolls.get_mut().retain(|pane, _| panes.has(*pane));
        let splits = panes.splits();
        sizes.get_mut().retain(|split, _| splits.contains(split));
    }

    /// Has a file's other tab take over what was typed in this one.
    pub(super) fn spread(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.documents[index].editor.read(cx).text().clone();
        // What saving did to the text is saved. The editor may tell of it more than once.
        let tidied = &mut self.documents[index].tidied;
        *tidied = tidied.take().filter(|tidied| *tidied == text);
        let saved = tidied.is_some();
        for other in self.all_at(&self.documents[index].path.clone()) {
            let document = &mut self.documents[other];
            document.dirty = !saved;
            let editor = document.editor.clone();
            let Some(edit) = difference(editor.read(cx).text(), &text) else { continue };
            document.echo = true;
            let focused = window.focused(cx);
            editor.update(cx, |editor, cx| {
                let start = editor.text().position_to_offset(&edit.range.start);
                let end = editor.text().position_to_offset(&edit.range.end);
                let (cursor, scroll) = (editor.cursor(), editor.scroll_offset());
                let cursor = match cursor {
                    _ if cursor >= end => cursor - (end - start) + edit.new_text.len(),
                    _ => cursor.min(start),
                };
                editor.apply_lsp_edits(&vec![edit], window, cx);
                editor.set_cursor_position(editor.text().offset_to_position(cursor), window, cx);
                editor.set_scroll_offset(scroll, cx);
            });
            // Moving the cursor also takes the focus.
            if let Some(focused) = focused {
                focused.focus(window, cx);
            }
        }
    }

    /// Has a file's other tab know that it was saved.
    pub(super) fn saved_at(&mut self, index: usize, cx: &App) {
        let (stamp, format) = (self.documents[index].stamp, self.documents[index].format);
        for other in self.all_at(&self.documents[index].path.clone()) {
            let document = &mut self.documents[other];
            (document.stamp, document.format, document.dirty) = (stamp, format, false);
        }
        // They moved with the text, which is on the disk now.
        if !self.bookmarks.of(&self.documents[index].path).is_empty() {
            self.save_bookmarks();
        }
        self.tell_plugins(Topic::Saved, || json!({ "file": self.documents[index].path }), cx);
    }

    // Commands

    /// Opens the active file in another pane too, with the cursor where it is here.
    fn show_in(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active) else { return };
        let path = document.path.clone();
        let (at, scroll) = {
            let editor = document.editor.read(cx);
            (editor.cursor_position(), editor.scroll_offset())
        };
        let index = match self.open_in(&path, pane) {
            Some(index) => index,
            None => match self.open_view(&path, pane, window, cx) {
                Ok(index) => index,
                Err(error) => {
                    self.settle();
                    return self.set_status(format!("{}: {error:#}", path.display()), cx);
                }
            },
        };
        self.activate(index, window, cx);
        self.documents[index].editor.update(cx, |editor, cx| {
            editor.set_cursor_position(at, window, cx);
            editor.set_scroll_offset(scroll, cx);
        });
    }

    /// Moves a tab into a pane, in front of one there or behind them all.
    pub(super) fn put(
        &mut self, index: usize, pane: usize, before: Option<usize>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        self.turn_to(index);
        let from = self.pane(index);
        let next = self.neighbour(index);
        if from != pane {
            self.set_front(from, next);
        }
        let Some(document) = self.documents.get(index) else {
            self.split.compared = pane;
            self.settle();
            return self.activate(index, window, cx);
        };
        // It may be there already.
        let path = document.path.clone();
        if from != pane
            && let Some(other) = self.open_in(&path, pane)
        {
            self.turn_to(other);
            return self.remove(index, window, cx);
        }
        let mut document = self.documents.remove(index);
        document.pane = pane;
        let to = before.map_or(self.documents.len(), |before| before - (before > index) as usize);
        let to = to.min(self.documents.len());
        self.documents.insert(to, document);
        self.active = to;
        self.settle();
        self.activate(to, window, cx);
    }

    fn split_active(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active < self.documents.len() {
            let pane = self.split.divide(self.pane(self.active), down, true);
            self.show_in(pane, window, cx);
        }
    }

    fn split_off(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.neighbour(self.active).is_none() {
            return self.set_status("There is no other tab to leave behind", cx);
        }
        let pane = self.split.divide(self.pane(self.active), down, true);
        self.put(self.active, pane, None, window, cx);
    }

    pub(super) fn split_right(&mut self, _: &SplitRight, window: &mut Window, cx: &mut Context<Self>) {
        self.split_active(false, window, cx);
    }

    pub(super) fn split_down(&mut self, _: &SplitDown, window: &mut Window, cx: &mut Context<Self>) {
        self.split_active(true, window, cx);
    }

    pub(super) fn split_and_move(&mut self, _: &SplitAndMoveRight, window: &mut Window, cx: &mut Context<Self>) {
        self.split_off(false, window, cx);
    }

    pub(super) fn split_and_move_down(&mut self, _: &SplitAndMoveDown, window: &mut Window, cx: &mut Context<Self>) {
        self.split_off(true, window, cx);
    }

    pub(super) fn open_opposite(&mut self, _: &OpenInOppositeGroup, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.split.panes.opposite(self.pane(self.active)) {
            self.show_in(pane, window, cx);
        }
    }

    pub(super) fn move_opposite(&mut self, _: &MoveToOppositeGroup, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.split.panes.opposite(self.pane(self.active)) {
            self.put(self.active, pane, None, window, cx);
        }
    }

    pub(super) fn turn_split(&mut self, _: &ChangeSplitterOrientation, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(split) = self.split.panes.turn(self.pane(self.active)) {
            // Widths say nothing about heights.
            self.split.sizes.get_mut().remove(&split);
            cx.notify();
        }
    }

    /// Brings the tabs of some panes into the one with the cursor.
    fn merge(&mut self, gone: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane(self.active);
        self.documents.iter_mut().filter(|d| gone.contains(&d.pane)).for_each(|document| document.pane = pane);
        if gone.contains(&self.split.compared) {
            self.split.compared = pane;
        }
        while let Some(index) = (0..self.documents.len()).find(|index| {
            // Of a file that is there twice, the tab with the cursor stays.
            let twice = |other: &usize| other != index && self.pane(*other) == pane;
            let path = &self.documents[*index].path;
            *index != self.active && self.pane(*index) == pane && self.all_at(path).iter().any(twice)
        }) {
            self.active = self.leave(index);
            self.documents.remove(index);
        }
        self.settle();
        self.activate(self.active, window, cx);
    }

    /// Has the pane with the cursor take the place of the split it is in.
    pub(super) fn unsplit(&mut self, _: &Unsplit, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane(self.active);
        let gone = self.split.panes.unsplit(pane);
        self.merge(gone, window, cx);
    }

    /// Puts all tabs in one pane again.
    pub(super) fn unsplit_all(&mut self, _: &UnsplitAll, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane(self.active);
        let mut gone = std::mem::replace(&mut self.split.panes, Panes::One(pane)).all();
        gone.retain(|other| *other != pane);
        self.merge(gone, window, cx);
    }

    fn step_splitter(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.split.panes.step(self.pane(self.active), by);
        if self.is_split()
            && let Some(index) = self.front(pane)
        {
            self.activate(index, window, cx);
        }
    }

    pub(super) fn next_splitter(&mut self, _: &NextSplitter, window: &mut Window, cx: &mut Context<Self>) {
        self.step_splitter(1, window, cx);
    }

    pub(super) fn previous_splitter(&mut self, _: &PreviousSplitter, window: &mut Window, cx: &mut Context<Self>) {
        self.step_splitter(-1, window, cx);
    }

    pub(super) fn close_others(&mut self, _: &CloseOtherTabs, window: &mut Window, cx: &mut Context<Self>) {
        let others = self.tabs(self.pane(self.active));
        let others = others.filter(|index| *index != self.active && *index < self.documents.len());
        self.close_all(others.collect(), window, cx);
    }

    pub(super) fn close_every(&mut self, _: &CloseAllTabs, window: &mut Window, cx: &mut Context<Self>) {
        self.close_all((0..self.documents.len()).collect(), window, cx);
    }

    /// Closes several tabs, and saves what is in them.
    fn close_all(&mut self, tabs: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let editors: Vec<_> = tabs.iter().map(|index| self.documents[*index].editor.clone()).collect();
        // What stays open in another tab is not lost.
        let lost = |index: &&usize| {
            let document = &self.documents[**index];
            document.dirty && self.all_at(&document.path).iter().all(|other| tabs.contains(other))
        };
        let mut unsaved: Vec<PathBuf> = tabs.iter().filter(lost).map(|i| self.documents[*i].path.clone()).collect();
        let close = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            for editor in &editors {
                if let Some(index) = this.documents.iter().position(|document| document.editor == *editor) {
                    this.remove(index, window, cx);
                }
            }
        };
        unsaved.sort();
        unsaved.dedup();
        let lost = self.save_closing(unsaved, window, cx);
        self.if_lost(lost, window, cx, close);
    }

    // Drawing

    pub(super) fn render_editors(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        self.render_panes(&self.split.panes, cx)
    }

    fn render_panes(&self, panes: &Panes, cx: &mut Context<Self>) -> AnyElement {
        let (id, down, [first, second]) = match panes {
            Panes::One(pane) => return self.render_pane(*pane, cx).into_any_element(),
            Panes::Two { id, down, parts } => (*id, *down, &**parts),
        };
        let group = if down { v_resizable(("split-down", id)) } else { h_resizable(("split-right", id)) };
        let gap = div().size_full().map(|side| match down {
            true => side.pb(px(frame::GAP)),
            false => side.pr(px(frame::GAP)),
        });
        group
            .with_state(&self.split.sizes(id, cx))
            .with_handle_appearance(Rc::new(|_, _, _| Some(Empty.into_any_element())))
            .child(resizable_panel().child(gap.child(self.render_panes(first, cx))))
            .child(resizable_panel().child(self.render_panes(second, cx)))
            .into_any_element()
    }

    fn render_tab(&self, index: usize, shown: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let document = &self.documents[index];
        let this = cx.entity().downgrade();
        let split = self.is_split();
        let alone = self.neighbour(index).is_none();
        let path = document.path.clone();
        let menu = move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
            let item = |label: &'static str, act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                let this = this.clone();
                // What the commands do is about the active tab.
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| {
                        if index < this.documents.len() {
                            this.turn_to(index);
                            act(this, window, cx);
                        }
                    })
                    .ok();
                })
            };
            let copied = path.display().to_string();
            let menu = menu
                .item(item("Close", |this, w, cx| this.close(this.active, w, cx)))
                .item(item("Close Other Tabs", |this, w, cx| this.close_others(&CloseOtherTabs, w, cx)))
                .item(item("Close All Tabs", |this, w, cx| this.close_every(&CloseAllTabs, w, cx)))
                .separator()
                .item(PopupMenuItem::new("Copy Path").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                }))
                .item(item("Annotate with Git Blame", |this, w, cx| this.annotate(&Annotate, w, cx)))
                .separator();
            let menu = menu
                .item(item("Split Right", |this, w, cx| this.split_active(false, w, cx)))
                .item(item("Split and Move Right", |this, w, cx| this.split_off(false, w, cx)).disabled(alone))
                .item(item("Split Down", |this, w, cx| this.split_active(true, w, cx)))
                .item(item("Split and Move Down", |this, w, cx| this.split_off(true, w, cx)).disabled(alone));
            if !split {
                return menu;
            }
            menu.separator()
                .item(item("Open in Opposite Group", |this, w, cx| this.open_opposite(&OpenInOppositeGroup, w, cx)))
                .item(item("Move to Opposite Group", |this, w, cx| this.move_opposite(&MoveToOppositeGroup, w, cx)))
                .item(item("Change Splitter Orientation", |this, w, cx| {
                    this.turn_split(&ChangeSplitterOrientation, w, cx)
                }))
                .item(item("Unsplit", |this, w, cx| this.unsplit(&Unsplit, w, cx)))
                .item(item("Unsplit All", |this, w, cx| this.unsplit_all(&UnsplitAll, w, cx)))
        };
        let typing = self.typing && index == self.active;
        let tab = chosen_tab(false).id(("tab", index));
        self.draggable(tab, index, document.name(), cx)
            .debug_selector(move || format!("tab-{index}"))
            .gap(px(5.))
            .pl(px(7.))
            .pr(px(2.))
            .map(|tab| match shown {
                true => lit(tab, typing),
                false => tab.hover(|tab| tab.bg(look::FRAME.rgb())),
            })
            .on_click(cx.listener(move |this, _, w, cx| {
                let here = this.here(cx);
                this.activate(index, w, cx);
                this.trail.left(here, this.here(cx));
            }))
            .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, w, cx| this.close(index, w, cx)))
            .child(icons::file(&document.path))
            .child(
                div()
                    .pt(px(1.))
                    .when_some(self.vcs.kinds.get(&document.path), |name, kind| name.text_color(vcs::color(*kind)))
                    .child(match document.dirty {
                        true => format!("{} •", document.name()),
                        false => document.name(),
                    }),
            )
            .child(
                frame::tool(("close", index), icons::CLOSE, 18., keymap::tip("Close", &CloseTab, cx), true)
                    .ml(px(-3.))
                    .rounded(px(4.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close(index, window, cx);
                    })),
            )
            .context_menu(menu)
    }

    fn render_pane(&self, pane: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let front = self.front(pane);
        let (tabs, last): (Vec<_>, Vec<_>) = self.tabs(pane).partition(|index| *index < self.documents.len());
        let tabs: Vec<_> = tabs.into_iter().map(|index| self.render_tab(index, Some(index) == front, cx)).collect();
        let compared = front == Some(self.documents.len());
        let tabs = header()
            .id(("documents", pane))
            .gap(px(4.))
            .px(px(6.))
            .overflow_x_scroll()
            .track_scroll(&self.split.scroll(pane))
            .children(tabs)
            .children((!last.is_empty()).then(|| self.render_change_tab(compared, cx)).flatten())
            .children(self.render_rest(pane, cx));
        let shown = front.and_then(|index| Some((index, self.documents.get(index)?)));
        card(cx)
            .map(|area| match shown {
                Some((index, document)) => area
                    .child(tabs)
                    // The column at the left is painted last, as it goes by where the code is.
                    .child(div().flex_1().min_h_0().flex().flex_row_reverse().child(
                        self.with_hint(div(), &document.editor, cx)
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .relative()
                            .capture_any_mouse_down(cx.listener(move |this, event, window, cx| {
                                if this.active != index && index < this.documents.len() {
                                    this.turn_to(index);
                                    cx.notify();
                                }
                                this.click_page(event, window, cx);
                            }))
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(
                                self.with_templates(div(), &document.editor, cx).h_full().ml(px(-page::INSET)).child(
                                    Editor::new(&document.editor)
                                        // The size without space above the code.
                                        .xsmall()
                                        .gutter_style(page::gutter_style(cx))
                                        .h_full()
                                        .line_height(px(look::code_line(cx)))
                                        .font_features(look::features(cx))
                                        .bordered(false)
                                        .readonly(document.generated())
                                        .when(document.buffer.is_some(), |editor| {
                                            let (state, page) = (document.editor.clone(), document.page.clone());
                                            let readonly = document.generated();
                                            let scratch = self.is_scratch_to_run(&document.path);
                                            editor.context_menu(move |menu, _, cx| {
                                                {
                                                    let tested = !page.tests.borrow().is_empty();
                                                    let menu = if scratch { menu.menu("Run Scratch File", Box::new(RunScratch)).separator() } else { menu };
                                                    code::menu(menu, &state, readonly, tested, cx)
                                                }
                                            })
                                        }),
                                ),
                            )
                            .child(self.render_page(document, cx))
                            .children(self.render_beside(document, cx))
                            .children(self.render_tally(document, cx))
                            .children((index == self.active).then(|| self.render_peek(cx)).flatten())
                            .children(self.render_zones(pane, cx)),
                    ).children(self.render_blame(index, document, cx))),
                None if let Some(compare) = &self.compare
                    && compared => {
                    let change = div().relative().flex_1().min_h_0().flex().flex_col();
                    let change = change.child(self.render_change(compare, cx)).children(self.render_zones(pane, cx));
                    area.child(tabs).child(change)
                }
                None => area
                    .items_center()
                    .justify_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(shortcuts(self.scan.is_some(), cx)),
            })
            .child(corners())
    }
}
