//! What shows once the cursor rests: the light bulb, where something can be
//! fixed or refactored, and the other uses of the name at the cursor.

use lsp_types::CodeActionKind;
use ropey::Rope;

use super::*;
use crate::look::Shade;

const DELAY: Duration = Duration::from_millis(400);

pub(super) struct Rest {
    /// The text and the cursor that all this is about.
    seen: Option<(EntityId, Rope, usize)>,
    /// The row of the light bulb, and its color.
    bulb: Option<(EntityId, usize, Shade)>,
    /// The places that are marked.
    pub same: Vec<Range<usize>>,
    _asking: gpui_kit::Task<()>,
}

impl Default for Rest {
    fn default() -> Self {
        Self { seen: None, bulb: None, same: Vec::new(), _asking: gpui_kit::Task::ready(()) }
    }
}

impl Workspace {
    /// The row where an editor has the light bulb.
    pub(super) fn bulb(&self, editor: &Entity<EditorState>) -> Option<(usize, Shade)> {
        let (_, row, color) = self.rest.bulb.filter(|(at, ..)| *at == editor.entity_id())?;
        Some((row, color))
    }

    /// Asks once the cursor has been in one place for a moment.
    pub(super) fn rested(&mut self, editor: &Entity<EditorState>, cx: &mut Context<Self>) {
        if self.documents.get(self.active).is_none_or(|document| document.editor != *editor) {
            return;
        }
        let state = editor.read(cx);
        let (id, cursor) = (editor.entity_id(), state.cursor());
        let old = self.rest.seen.as_ref();
        if old.is_some_and(|(seen, text, at)| *seen == id && *at == cursor && text == state.text()) {
            return;
        }
        let text = state.text().clone();
        let edited = old.is_none_or(|(seen, old, _)| *seen != id || *old != text);
        let row = text.offset_to_position(cursor).line as usize;
        // It stays in its row, so that it does not flicker.
        if edited || self.rest.bulb.is_some_and(|(_, at, _)| at != row) {
            self.rest.bulb = None;
        }
        if edited || !self.rest.same.iter().any(|place| (place.start..=place.end).contains(&cursor)) {
            self.unmark(cx);
        }
        self.rest.seen = Some((id, text.clone(), cursor));
        self.rest._asking = gpui_kit::Task::ready(());
        let settings = Settings::of(cx);
        let (bulb, same) = (settings.bulb, settings.mark_same);
        let document = &self.documents[self.active];
        let Some(buffer) = document.buffer.clone().filter(|_| !document.generated()) else { return };
        self.rest._asking = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DELAY).await;
            let same = same && !csharp::name_at(&text, cursor).is_empty();
            let places = same.then(|| buffer.same(&text, cursor));
            let fixes = bulb.then(|| buffer.fixes(&text, cursor..cursor));
            let own = this.update(cx, |this, cx| this.own_fixes(&text, cursor..cursor, cx)).ok().filter(|_| bulb);
            if let Some(places) = places {
                let places = places.await.unwrap_or_default();
                this.update(cx, |this, cx| this.mark(places, cx)).ok();
            }
            if let Some(fixes) = fixes {
                let mut fixes = fixes.await.unwrap_or_default();
                if let Some(own) = own {
                    fixes.extend(own.await);
                }
                this.update(cx, |this, cx| this.light(id, row, &fixes, cx)).ok();
            }
        });
    }

    fn unmark(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.rest.same).is_empty() {
            let stops = self.documents.iter().filter_map(|document| document.stops.as_ref());
            stops.for_each(|stops| stops.mark(&[], cx));
        }
    }

    fn mark(&mut self, places: Vec<(Range<usize>, bool)>, cx: &mut Context<Self>) {
        self.unmark(cx);
        if let Some(stops) = self.documents.get(self.active).and_then(|document| document.stops.as_ref()) {
            stops.mark(&places, cx);
        }
        self.rest.same = places.into_iter().map(|(place, _)| place).collect();
    }

    fn light(&mut self, id: EntityId, row: usize, fixes: &[serde_json::Value], cx: &mut Context<Self>) {
        let path = self.documents.get(self.active).map(|document| &document.path);
        let problems = path.and_then(|path| self.checked.get(path)).into_iter().flatten();
        let wrong = problems.into_iter().any(|p| p.severity == Severity::Error && p.line as usize == row + 1);
        let fix = |fix: &serde_json::Value| {
            fix["kind"].as_str().is_some_and(|kind| kind.starts_with(CodeActionKind::QUICKFIX.as_str()))
        };
        let color = match fixes.iter().any(fix) {
            true if wrong => look::ERROR,
            true => look::WARNING,
            false => look::ASIDE_ICON,
        };
        self.rest.bulb = (!fixes.is_empty()).then_some((id, row, color));
        cx.notify();
    }
}
