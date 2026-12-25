//! The tabs of open files, on one side or on two. A file can be open on both
//! sides, in editors that follow each other.

use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use lsp_types::{Range as Span, TextEdit};
use ropey::Rope;

use super::*;

actions!([SplitRight, SplitDown, SplitAndMoveRight, Unsplit, NextSplitter, CloseOtherTabs, CloseAllTabs]);

/// The two sides, or one of them if there is no split.
#[derive(Default)]
pub(super) struct Split {
    /// What the side without the cursor shows. Without this it is the
    /// compared change, or its last file.
    beside: Option<Entity<EditorState>>,
    /// Whether the second side is below the first.
    down: bool,
    scrolls: [ScrollHandle; 2],
}

impl Split {
    /// An editor took the place of another.
    pub(super) fn moved(&mut self, old: &Entity<EditorState>, new: &Entity<EditorState>) {
        if self.beside.as_ref() == Some(old) {
            self.beside = Some(new.clone());
        }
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
    /// Whether a tab is on the second side.
    pub(super) fn side(&self, index: usize) -> bool {
        self.documents.get(index).is_some_and(|document| document.right)
    }

    pub(super) fn is_split(&self) -> bool {
        self.documents.iter().any(|document| document.right)
    }

    /// The tab that a side shows.
    pub(super) fn front(&self, right: bool) -> Option<usize> {
        let compared = (!right && self.compare.is_some()).then_some(self.documents.len());
        if self.side(self.active) == right && (self.active < self.documents.len() || compared.is_some()) {
            return Some(self.active);
        }
        let beside = self.split.beside.as_ref();
        let beside = beside.and_then(|editor| {
            self.documents.iter().position(|document| document.editor == *editor && document.right == right)
        });
        beside.or(compared).or_else(|| self.documents.iter().rposition(|document| document.right == right))
    }

    /// Where a file is open, with the side of the cursor first.
    pub(super) fn open_at(&self, path: &Path) -> Option<usize> {
        let of = |index: &usize| self.documents[*index].path == path;
        let right = self.side(self.active);
        let mut open = (0..self.documents.len()).filter(of);
        open.clone().find(|index| *index == self.active || self.side(*index) == right).or_else(|| open.next())
    }

    /// All tabs of a file.
    pub(super) fn all_at(&self, path: &Path) -> Vec<usize> {
        (0..self.documents.len()).filter(|index| self.documents[*index].path == path).collect()
    }

    /// Makes a tab the one that commands are about.
    pub(super) fn turn_to(&mut self, index: usize) {
        if self.side(index) != self.side(self.active) {
            self.split.beside = self.documents.get(self.active).map(|document| document.editor.clone());
        }
        self.active = index;
    }

    pub(super) fn show_tab(&self, index: usize) {
        let right = self.side(index);
        let place = (0..index).filter(|other| self.side(*other) == right).count();
        self.split.scrolls[right as usize].scroll_to_item(place);
    }

    /// The tab that takes the place of one on the same side.
    fn neighbour(&self, index: usize) -> Option<usize> {
        let right = self.side(index);
        let last = self.documents.len() + self.compare.is_some() as usize;
        let beside = |other: &usize| self.side(*other) == right;
        (index + 1..last).find(beside).or_else(|| (0..index).rev().find(beside))
    }

    /// Chooses what is shown before a tab goes away. Gives the active tab as
    /// it is counted afterwards.
    pub(super) fn leave(&mut self, index: usize) -> usize {
        let next = self.neighbour(index);
        if let (Some(gone), Some(beside)) = (self.documents.get(index), &self.split.beside)
            && gone.editor == *beside
        {
            self.split.beside = next.and_then(|next| self.documents.get(next)).map(|next| next.editor.clone());
        }
        let active = match index == self.active {
            true => next.or_else(|| self.front(!self.side(index))).unwrap_or_default(),
            false => self.active,
        };
        if active > index { active - 1 } else { active }
    }

    /// A split ends when a side has nothing left.
    pub(super) fn settle(&mut self) {
        if self.compare.is_none() && self.documents.iter().all(|document| document.right) {
            self.documents.iter_mut().for_each(|document| document.right = false);
        }
        if !self.is_split() {
            self.split.beside = None;
        }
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

    /// Opens the active file on the other side too.
    fn split_to(&mut self, down: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active) else { return };
        let (path, right) = (document.path.clone(), !document.right);
        let (at, scroll) = {
            let editor = document.editor.read(cx);
            (editor.cursor_position(), editor.scroll_offset())
        };
        if let Some(down) = down {
            self.split.down = down;
        }
        let open = self.all_at(&path).into_iter().find(|index| self.side(*index) == right);
        let index = match open {
            Some(index) => index,
            None => match self.open_view(&path, right, window, cx) {
                Ok(index) => index,
                Err(error) => return self.set_status(format!("{}: {error:#}", path.display()), cx),
            },
        };
        self.activate(index, window, cx);
        self.documents[index].editor.update(cx, |editor, cx| {
            editor.set_cursor_position(at, window, cx);
            editor.set_scroll_offset(scroll, cx);
        });
    }

    /// Moves the active file to the other side.
    fn move_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.active;
        let Some(document) = self.documents.get(index) else { return };
        let (path, right) = (document.path.clone(), !document.right);
        if self.neighbour(index).is_none() && !self.is_split() {
            return self.set_status("There is no other tab to leave behind", cx);
        }
        // It may be there already.
        if let Some(other) = self.all_at(&path).into_iter().find(|index| self.side(*index) == right) {
            self.turn_to(other);
            return self.remove(index, window, cx);
        }
        let next = self.neighbour(index).and_then(|next| self.documents.get(next));
        self.split.beside = next.map(|next| next.editor.clone());
        self.documents[index].right = right;
        self.settle();
        self.activate(index, window, cx);
    }

    pub(super) fn split_right(&mut self, _: &SplitRight, window: &mut Window, cx: &mut Context<Self>) {
        self.split_to((!self.is_split()).then_some(false), window, cx);
    }

    pub(super) fn split_down(&mut self, _: &SplitDown, window: &mut Window, cx: &mut Context<Self>) {
        self.split_to((!self.is_split()).then_some(true), window, cx);
    }

    pub(super) fn split_and_move(&mut self, _: &SplitAndMoveRight, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_split() {
            self.split.down = false;
        }
        self.move_over(window, cx);
    }

    /// Puts all tabs on one side again.
    pub(super) fn unsplit(&mut self, _: &Unsplit, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(index) = (0..self.documents.len()).find(|index| {
            // Of a file on both sides, the tab with the cursor stays.
            *index != self.active && self.all_at(&self.documents[*index].path).len() > 1
        }) {
            self.active = self.leave(index);
            self.documents.remove(index);
        }
        self.documents.iter_mut().for_each(|document| document.right = false);
        self.settle();
        self.activate(self.active, window, cx);
    }

    pub(super) fn next_splitter(&mut self, _: &NextSplitter, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_split()
            && let Some(index) = self.front(!self.side(self.active))
        {
            self.activate(index, window, cx);
        }
    }

    pub(super) fn close_others(&mut self, _: &CloseOtherTabs, window: &mut Window, cx: &mut Context<Self>) {
        let (active, right) = (self.active, self.side(self.active));
        let others = (0..self.documents.len()).filter(|index| *index != active && self.side(*index) == right);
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
        if !self.is_split() {
            return self.render_side(false, cx).into_any_element();
        }
        let down = self.split.down;
        let group = if down { v_resizable("split-down") } else { h_resizable("split-right") };
        let first = div().size_full().map(|side| match down {
            true => side.pb(px(frame::GAP)),
            false => side.pr(px(frame::GAP)),
        });
        group
            .with_handle_appearance(Rc::new(|_, _, _| Some(Empty.into_any_element())))
            .child(resizable_panel().child(first.child(self.render_side(false, cx))))
            .child(resizable_panel().child(self.render_side(true, cx)))
            .into_any_element()
    }

    fn render_tab(&self, index: usize, shown: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let document = &self.documents[index];
        let this = cx.entity().downgrade();
        let split = self.is_split();
        let alone = !split && self.neighbour(index).is_none();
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
            match split {
                false => menu
                    .item(item("Split Right", |this, w, cx| this.split_to(Some(false), w, cx)))
                    .item(item("Split and Move Right", |this, w, cx| {
                        this.split.down = false;
                        this.move_over(w, cx);
                    }).disabled(alone))
                    .item(item("Split Down", |this, w, cx| this.split_to(Some(true), w, cx)))
                    .item(item("Split and Move Down", |this, w, cx| {
                        this.split.down = true;
                        this.move_over(w, cx);
                    }).disabled(alone)),
                true => menu
                    .item(item("Open in Opposite Group", |this, w, cx| this.split_to(None, w, cx)))
                    .item(item("Move to Opposite Group", |this, w, cx| this.move_over(w, cx)))
                    .item(item("Change Splitter Orientation", |this, _, cx| {
                        this.split.down = !this.split.down;
                        cx.notify();
                    }))
                    .item(item("Unsplit", |this, w, cx| this.unsplit(&Unsplit, w, cx))),
            }
        };
        let typing = self.typing && index == self.active;
        chosen_tab(false)
            .id(("tab", index))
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

    fn render_side(&self, right: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let front = self.front(right);
        let tabs = (0..self.documents.len()).filter(|index| self.side(*index) == right);
        let tabs: Vec<_> = tabs.map(|index| self.render_tab(index, Some(index) == front, cx)).collect();
        let compared = front == Some(self.documents.len());
        let tabs = header()
            .id(("documents", right as usize))
            .gap(px(4.))
            .px(px(6.))
            .overflow_x_scroll()
            .track_scroll(&self.split.scrolls[right as usize])
            .children(tabs)
            .children((!right).then(|| self.render_change_tab(compared, cx)).flatten());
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
                            .children((index == self.active).then(|| self.render_peek(cx)).flatten()),
                    ).children(self.render_blame(index, document, cx))),
                None if let Some(compare) = &self.compare
                    && compared => area.child(tabs).child(self.render_change(compare, cx)),
                None => area
                    .items_center()
                    .justify_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(shortcuts(self.scan.is_some(), cx)),
            })
            .child(corners())
    }
}
