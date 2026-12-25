//! Live templates in the editor.

use gpui_kit::component::input::{Enter, Input, InputState, Textarea, TextareaState};
use lsp_types::TextEdit;
use ropey::Rope;

use super::*;
use crate::snippets::{self, Expansion, Filling, Place, Snippet};

actions!([NextPlace, AcceptPlace, PreviousPlace, LeaveTemplate]);

/// The word that ends at `cursor`.
fn word_start(text: &Rope, cursor: usize) -> usize {
    let word = text.slice(..cursor).chars_at(cursor).reversed().take_while(|c| c.is_alphanumeric() || *c == '_');
    cursor - word.map(char::len_utf8).sum::<usize>()
}

impl Workspace {
    fn templates(&self, text: &Rope, at: usize, cx: &App) -> Vec<Expansion> {
        let Some(document) = self.documents.get(self.active) else { return Vec::new() };
        if document::language(&document.path) != "csharp" || document.generated() {
            return Vec::new();
        }
        let file = document.path.file_stem().unwrap_or_default().to_string_lossy();
        // What the user wrote goes before what a plugin brings under the same name.
        let own = &Settings::of(cx).snippets;
        let free = |one: &&Snippet| own.iter().all(|other| other.name != one.name);
        let brought = plugins::on(cx).flat_map(|plugin| &plugin.snippets).filter(free);
        let all: Vec<_> = own.iter().chain(brought).cloned().collect();
        snippets::offered(&all, &text.to_string(), at, &file)
    }

    /// Keeps the places of a template where they are, and starts with those of
    /// one that was just written.
    pub(super) fn fill(&mut self, editor: &Entity<EditorState>, event: &InputEditsEvent, cx: &mut Context<Self>) {
        if self.documents.get(self.active).is_none_or(|document| document.editor != *editor) {
            return;
        }
        for (edit, text) in event.edits() {
            if let Some((_, filling)) = self.filling.as_mut().filter(|(of, _)| of == editor) {
                filling.follow(edit.start_byte..edit.old_end_byte, edit.new_end_byte);
            }
            // It takes the place of its name.
            if edit.old_end_byte == edit.start_byte || edit.new_end_byte - edit.start_byte < 2 {
                continue;
            }
            let written = text.slice(edit.start_byte..edit.new_end_byte).to_string();
            let mut before = text.clone();
            before.remove(edit.start_byte..edit.new_end_byte);
            let document = &self.documents[self.active];
            let offered = document.buffer.as_ref().and_then(|buffer| buffer.expansion(&written));
            let offered = offered.or_else(|| document.markup.as_ref()?.expansion(&written));
            let found = offered.or_else(|| {
                self.templates(&before, edit.start_byte, cx).into_iter().find(|one| one.text == written)
            });
            if let Some(found) = found {
                self.filling = Some((editor.clone(), Filling::new(found, edit.start_byte)));
                // The editor puts its cursor first.
                let this = cx.entity().downgrade();
                cx.defer(move |cx| {
                    this.update(cx, |this, cx| this.select_place(cx)).ok();
                });
            }
        }
    }

    /// Writes the end of a tag when its `>` was typed.
    pub(super) fn end_tag(&self, editor: &Entity<EditorState>, event: &InputEditsEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active).filter(|document| document.editor == *editor) else {
            return;
        };
        let razor = lsp::Language::of(&document.path).is_some_and(|(_, name)| name == lsp::RAZOR);
        let html = razor || document.markup.as_ref().is_some_and(|markup| markup.kind() == markup::Kind::Html);
        if !razor && document.markup.is_none() {
            return;
        }
        let edits = event.edits();
        let [(edit, text)] = edits else { return };
        let (start, end) = (edit.start_byte, edit.new_end_byte);
        if edit.old_end_byte != start || end != start + 1 || text.slice(start..end) != ">" {
            return;
        }
        let whole = text.to_string();
        let Some(tag) = markup::end_tag(&whole, end, html).filter(|_| !razor || markup::is_html(&whole, start)) else {
            return;
        };
        let editor = editor.clone();
        window.defer(cx, move |window, cx| {
            editor.update(cx, |editor, cx| {
                // Unless something else was typed or undone since.
                if editor.cursor() == end && editor.text().to_string() == whole {
                    editor.insert(tag, window, cx);
                    editor.set_selections(vec![(end..end, false)], cx);
                }
            });
        });
    }

    fn select_place(&mut self, cx: &mut Context<Self>) {
        let Some((editor, filling)) = &self.filling else { return };
        let places = filling.now().iter().map(|range| (range.clone(), false)).collect();
        editor.update(cx, |editor, cx| editor.set_selections(places, cx));
        if filling.done() {
            self.filling = None;
        }
        cx.notify();
    }

    /// Whether the keys are for a template and not for a menu in front.
    fn is_filling(&mut self, cx: &App) -> bool {
        let Some((editor, filling)) = &self.filling else { return false };
        let state = editor.read(cx);
        if !filling.holds(state.cursor()) {
            self.filling = None;
            return false;
        }
        !state.completion_menu_state().open && !state.code_action_menu_state().open
    }

    fn next_place(&mut self, _: &NextPlace, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_filling(cx) {
            return self.step_place(true, cx);
        }
        // Tab also writes the template whose name is in front of the cursor.
        let Some(document) = self.documents.get(self.active) else { return cx.propagate() };
        let editor = document.editor.clone();
        let state = editor.read(cx);
        if state.completion_menu_state().open {
            let enter = Box::new(Enter { secondary: false, shift: false });
            editor.update(cx, |editor, cx| editor.route_overlay_action(enter, window, cx));
            return;
        }
        let selections = state.selections();
        let (text, cursor) = (state.text().clone(), state.cursor());
        let start = word_start(&text, cursor);
        if selections.len() != 1 || !selections[0].0.is_empty() || start == cursor {
            return cx.propagate();
        }
        let name = text.slice(start..cursor).to_string();
        let mut before = text.clone();
        before.remove(start..cursor);
        let Some(found) = self.templates(&before, start, cx).into_iter().find(|one| one.name == name) else {
            return cx.propagate();
        };
        let range = lsp_types::Range { start: text.offset_to_position(start), end: text.offset_to_position(cursor) };
        let edit = TextEdit { range, new_text: found.text };
        editor.update(cx, |editor, cx| editor.apply_lsp_edits(&vec![edit], window, cx));
    }

    fn step_place(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some((_, filling)) = &mut self.filling {
            filling.step(forward);
        }
        self.select_place(cx);
    }

    /// Puts the keys of templates on the element around the editor.
    pub(super) fn with_templates(&self, area: Div, editor: &Entity<EditorState>, cx: &mut Context<Self>) -> Div {
        let filling = self.filling.as_ref().is_some_and(|(of, _)| of == editor);
        area.key_context(if filling { "Template Filling" } else { "Template" })
            .on_action(cx.listener(Self::next_place))
            .on_action(cx.listener(|this, _: &AcceptPlace, _, cx| match this.is_filling(cx) {
                true => this.step_place(true, cx),
                false => cx.propagate(),
            }))
            .on_action(cx.listener(|this, _: &PreviousPlace, _, cx| match this.is_filling(cx) {
                true => this.step_place(false, cx),
                false => cx.propagate(),
            }))
            .on_action(cx.listener(|this, _: &LeaveTemplate, _, cx| {
                if !this.is_filling(cx) {
                    return cx.propagate();
                }
                this.filling = None;
                cx.notify();
            }))
    }
}

const NOTE: &str = "$1, $2 … are filled in one after the other, ${1:text} starts with a text, and the cursor ends at $0. \
    $CLASS is the type around it and $FILE the name of the file.";
const PLACES: [(&str, Place); 4] = [
    ("Statements", Place::Statement),
    ("Members of a type", Place::Member),
    ("Types", Place::Type),
    ("Anywhere in code", Place::Anywhere),
];

/// The page of the settings with the live templates.
pub(super) struct TemplateEditor {
    all: Vec<Snippet>,
    shown: usize,
    pub(super) name: Entity<InputState>,
    about: Entity<InputState>,
    pub(super) body: Entity<TextareaState>,
    _typing: Vec<Subscription>,
}

impl TemplateEditor {
    pub fn new(own: &[Snippet], window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx));
        let about = cx.new(|cx| InputState::new(window, cx));
        let body = cx.new(|cx| TextareaState::new(window, cx));
        let typing = vec![
            cx.subscribe(&name, |this, input, event: &InputEvent, cx| {
                this.typed(event, input.read(cx).value().trim().to_string(), |one| &mut one.name, cx)
            }),
            cx.subscribe(&about, |this, input, event: &InputEvent, cx| {
                this.typed(event, input.read(cx).value().trim().to_string(), |one| &mut one.about, cx)
            }),
            cx.subscribe(&body, |this, input, event: &InputEvent, cx| {
                this.typed(event, input.read(cx).value().to_string(), |one| &mut one.body, cx)
            }),
        ];
        let mut this = Self { all: snippets::all(own), shown: 0, name, about, body, _typing: typing };
        this.show(0, window, cx);
        this
    }

    fn typed(
        &mut self,
        event: &InputEvent,
        text: String,
        field: fn(&mut Snippet) -> &mut String,
        cx: &mut Context<Self>,
    ) {
        if let (InputEvent::Change, Some(one)) = (event, self.all.get_mut(self.shown)) {
            *field(one) = text;
            cx.notify();
        }
    }

    /// Those to keep.
    pub fn own(&self) -> Vec<Snippet> {
        snippets::own(&self.all)
    }

    fn show(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = at;
        let one = self.all.get(at).cloned().unwrap_or_default();
        self.name.update(cx, |input, cx| input.set_value(one.name, window, cx));
        self.about.update(cx, |input, cx| input.set_value(one.about, window, cx));
        self.body.update(cx, |input, cx| input.set_value(one.body, window, cx));
        cx.notify();
    }

    pub fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.all.push(Snippet::default());
        self.show(self.all.len() - 1, window, cx);
        self.name.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Those that came with the program stay in the list, to be brought back.
    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown < snippets::built_in() {
            self.all[self.shown].body.clear();
        } else {
            self.all.remove(self.shown);
            self.shown -= 1;
        }
        self.show(self.shown, window, cx);
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.all[self.shown] = snippets::all(&[]).swap_remove(self.shown);
        self.show(self.shown, window, cx);
    }
}

impl Render for TemplateEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quiet = cx.theme().muted_foreground;
        let one = self.all[self.shown].clone();
        let came = self.shown < snippets::built_in();
        let changed = came && !snippets::own(std::slice::from_ref(&one)).is_empty();
        let rows = self.all.iter().enumerate().map(|(at, one)| {
            let name = if one.name.is_empty() { "New template".to_string() } else { one.name.clone() };
            div()
                .id(("template", at))
                .flex()
                .flex_none()
                .gap(px(8.))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(at == self.shown, |row| row.bg(look::SELECTED.rgb()))
                .when(one.body.is_empty(), |row| row.text_color(quiet).line_through())
                .child(name)
                .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(one.about.clone()))
                .on_click(cx.listener(move |this, _, window, cx| this.show(at, window, cx)))
        });
        let rows = rows.collect::<Vec<_>>();
        let place = PLACES.iter().find(|(_, place)| *place == one.place).map_or("", |(label, _)| label);
        let this = cx.entity();
        let place = Button::new("place").outline().small().label(place).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                PLACES.into_iter().fold(menu, |menu, (label, place)| {
                    let this = this.clone();
                    menu.item(PopupMenuItem::new(label).checked(place == one.place).on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.all[this.shown].place = place;
                            cx.notify();
                        });
                    }))
                })
            },
        );
        let line = |label: &'static str| {
            div().flex().flex_none().items_center().gap(px(10.)).child(div().w(px(90.)).flex_none().child(label))
        };
        let button = |id, label| Button::new(id).outline().small().label(label);
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .id("templates")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .p(px(4.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(8.))
                    .child(button("add", "Add").on_click(cx.listener(|this, _, window, cx| this.add(window, cx))))
                    .child(
                        button("remove", "Remove")
                            .disabled(one.body.is_empty() && came)
                            .on_click(cx.listener(|this, _, window, cx| this.remove(window, cx))),
                    )
                    .child(
                        button("restore", "Restore")
                            .disabled(!changed)
                            .on_click(cx.listener(|this, _, window, cx| this.restore(window, cx))),
                    ),
            )
            // The name is what the program knows its own ones by.
            .child(line("Abbreviation:").child(div().w(px(160.)).child(Input::new(&self.name).small().disabled(came))))
            .child(line("Description:").child(div().flex_1().child(Input::new(&self.about).small())))
            .child(line("Offered for:").child(place))
            .child(look::code(div(), cx).flex_none().h(px(140.)).child(Textarea::new(&self.body).h_full()))
            .child(div().flex_none().text_xs().text_color(quiet).child(NOTE))
    }
}
