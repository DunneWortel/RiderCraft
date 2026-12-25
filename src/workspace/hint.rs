//! Parameter info: the signatures of the call around the cursor.

use std::rc::Rc;

use anyhow::Result;
use gpui_kit::component::{
    ActiveTheme as _, ThemeStyled as _,
    input::{EditorState, InputEditsEvent},
};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, Context, Div, Entity, FontWeight, HighlightStyle, StyledText, Task, Window, actions,
    anchored, deferred, div, point, px,
};
use ropey::Rope;

use super::Workspace;
use crate::{csharp::Signatures, settings::Settings};

actions!([ParameterInfo, HideHint, NextSignature, PreviousSignature]);

/// How many overloads are listed at once.
const SHOWN: usize = 6;

/// Parameter info follows the cursor until the call ends.
pub(super) struct Hint {
    editor: Entity<EditorState>,
    /// What the server was last asked about.
    text: Rope,
    cursor: usize,
    /// Where the popup is, so that it stays put while typing.
    at: usize,
    /// `None` until the first answer.
    pub(super) shown: Option<Rc<Signatures>>,
    /// The user chose the signature, not the server.
    chosen: bool,
    _asking: Task<()>,
}

impl Workspace {
    pub(super) fn parameter_info(&mut self, _: &ParameterInfo, _: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active).filter(|d| d.buffer.is_some()) else {
            return self.set_status("This needs an open file of code and support for its language", cx);
        };
        let editor = document.editor.clone();
        self.ask_signatures(editor, true, cx);
    }

    /// Opens the popup after typing what starts a list of parameters.
    pub(super) fn typed(&mut self, editor: Entity<EditorState>, event: &InputEditsEvent, cx: &mut Context<Self>) {
        if !Settings::of(cx).signatures {
            return;
        }
        let [(edit, text)] = event.edits() else { return };
        // The editor adds the closing bracket.
        let inserted = edit.start_byte..edit.new_end_byte;
        if edit.old_end_byte != edit.start_byte || inserted.len() > 2 {
            return;
        }
        let opens = text.slice(inserted).chars().next().is_some_and(|c| "(,[<".contains(c));
        let active = self.documents.get(self.active).is_some_and(|document| document.editor == editor);
        if opens && active {
            self.ask_signatures(editor, false, cx);
        }
    }

    /// Asks again when the cursor or the text is no longer what the popup is
    /// about.
    pub(super) fn follow(&mut self, editor: Entity<EditorState>, window: &mut Window, cx: &mut Context<Self>) {
        self.rested(&editor, cx);
        // The other tab of the file changes too, but nobody types there.
        let document = self.documents.get(self.active).filter(|document| document.editor == editor);
        if document.and_then(|document| document.buffer.as_ref()).is_some_and(|b| b.follow(editor.read(cx))) {
            editor.update(cx, |editor, cx| editor.show_completions(window, cx));
        }
        let Some(hint) = self.hint.as_ref().filter(|hint| hint.editor == editor) else { return };
        let state = editor.read(cx);
        if state.cursor() != hint.cursor || *state.text() != hint.text {
            self.ask_signatures(editor, false, cx);
        }
        // Also moves the popup when the editor scrolls.
        cx.notify();
    }

    fn ask_signatures(&mut self, editor: Entity<EditorState>, explicit: bool, cx: &mut Context<Self>) {
        let document = self.documents.iter().find(|document| document.editor == editor);
        let Some(buffer) = document.and_then(|document| document.buffer.clone()) else { return };
        let state = editor.read(cx);
        let (text, cursor) = (state.text().clone(), state.cursor());
        let answer = buffer.signatures(&text, cursor);
        let _asking = cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| this.show_signatures(answer, explicit, cx)).ok();
        });
        let old = self.hint.take().filter(|hint| hint.editor == editor);
        let (at, shown, chosen) =
            old.map_or((cursor, None, false), |old| (old.at.min(cursor), old.shown, old.chosen));
        self.hint = Some(Hint { editor, text, cursor, at, shown, chosen, _asking });
    }

    fn show_signatures(&mut self, answer: Result<Option<Signatures>>, explicit: bool, cx: &mut Context<Self>) {
        cx.notify();
        let mut found = match answer {
            Ok(Some(found)) => found,
            Ok(None) => {
                self.hint = None;
                if explicit {
                    self.set_status("There is no call around the cursor", cx);
                }
                return;
            }
            Err(error) => {
                self.hint = None;
                return log::warn!("asking for signatures: {error:#}");
            }
        };
        let Some(hint) = &mut self.hint else { return };
        match &hint.shown {
            Some(old) if old.list == found.list => {
                if hint.chosen {
                    found.selected = old.selected;
                }
            }
            // Another call, such as one inside the first.
            _ => (hint.at, hint.chosen) = (hint.cursor, false),
        }
        hint.shown = Some(Rc::new(found));
    }

    fn hide_hint(&mut self, _: &HideHint, _: &mut Window, cx: &mut Context<Self>) {
        // The menu is in front.
        if self.menu_open(cx) {
            return cx.propagate();
        }
        self.hint = None;
        cx.notify();
    }

    fn choose_signature(&mut self, forward: bool, cx: &mut Context<Self>) {
        let menu = self.menu_open(cx);
        match self.hint.as_mut().and_then(|hint| Some((hint.shown.as_mut()?, &mut hint.chosen))) {
            Some((shown, chosen)) if !menu && shown.list.len() > 1 => {
                let count = shown.list.len();
                let shown = Rc::make_mut(shown);
                shown.selected = (shown.selected + if forward { 1 } else { count - 1 }) % count;
                *chosen = true;
                cx.notify();
            }
            // As without the popup.
            _ => cx.propagate(),
        }
    }

    fn menu_open(&self, cx: &Context<Self>) -> bool {
        self.hint.as_ref().is_some_and(|hint| {
            let editor = hint.editor.read(cx);
            editor.completion_menu_state().open || editor.code_action_menu_state().open
        })
    }

    /// Puts the popup and its keys on the element around the editor.
    pub(super) fn with_hint(&self, area: Div, editor: &Entity<EditorState>, cx: &mut Context<Self>) -> Div {
        let hint = self.hint.as_ref().filter(|hint| hint.editor == *editor);
        let Some((hint, shown)) = hint.and_then(|hint| Some((hint, hint.shown.as_ref()?))) else {
            return area;
        };
        let area = area
            .key_context("Hint")
            .on_action(cx.listener(Self::hide_hint))
            .on_action(cx.listener(|this, _: &NextSignature, _, cx| this.choose_signature(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousSignature, _, cx| this.choose_signature(false, cx)));

        let state = editor.read(cx);
        let place = state.range_to_bounds(&(hint.at..hint.at));
        // Not while its line is scrolled away.
        let Some(place) = place.filter(|place| state.input_bounds().contains(&place.center())) else {
            return area;
        };
        let muted = cx.theme().muted_foreground;
        let bold = HighlightStyle { font_weight: Some(FontWeight::BOLD), ..Default::default() };
        let count = shown.list.len();
        let first = shown.selected.saturating_sub(SHOWN / 2).min(count.saturating_sub(SHOWN));
        let rows = shown.list.iter().enumerate().skip(first).take(SHOWN).map(|(index, signature)| {
            let parameter = signature.parameter(shown.parameter);
            let marked = parameter.map(|parameter| (parameter.range.clone(), bold));
            div()
                .px_1()
                .rounded(cx.theme().radius)
                .when(count > 1 && index == shown.selected, |row| row.bg(cx.theme().accent))
                .child(StyledText::new(signature.label.clone()).with_highlights(marked))
        });
        let signature = &shown.list[shown.selected];
        let parameter = signature.parameter(shown.parameter).filter(|p| !p.about.is_empty());
        let about = |text: String| div().px_1().text_color(muted).child(text);
        let popup = div()
            .debug_selector(|| "hint".into())
            .popover_style(cx)
            .occlude()
            .flex()
            .flex_col()
            .max_w(px(720.))
            .p_1()
            .text_sm()
            .children(rows)
            .when(count > SHOWN, |popup| popup.child(about(format!("{} of {count}", shown.selected + 1))))
            .when(!signature.about.is_empty(), |popup| popup.child(about(signature.about.clone())))
            .children(parameter.map(|p| about(format!("{}: {}", &signature.label[p.range.clone()], p.about))));
        // Above the line: completion opens below it.
        let popup = anchored()
            .attach(place, Anchor::TopLeft)
            .anchor(Anchor::BottomLeft)
            .offset(point(px(0.), px(-4.)))
            .child(popup);
        area.child(deferred(popup))
    }
}
