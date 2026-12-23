use std::{collections::HashMap, ops::Range, rc::Rc};

use anyhow::Result;
use gpui::{
    App, Bounds, Context, Font, Hsla, Pixels, Point, ShapedLine, SharedString, Task, TextAlign,
    TextRun, Window, fill, point, size,
};
use lsp_types::{InlayHint, InlayHintKind, InlayHintLabel};
use ropey::Rope;
use std::time::Duration;

use crate::input::display_map::InlineFragment;
use crate::input::{EditorMode, InputBaseState, Lsp, RopeExt};

/// A provider of inlay hints: short labels, such as an inferred type or a
/// parameter name, drawn between the characters of the text without being
/// part of it.
///
/// This is the editor counterpart of the LSP `textDocument/inlayHint`
/// request. Like the other providers on [`Lsp`](crate::input::Lsp), it is
/// fetched asynchronously when the document changes and its result is
/// cached. Hints are read-only: the caret steps over them, and selecting or
/// copying text leaves them out. Edits move a hint along with the text around
/// it, and an edit that replaces the text on both sides of it removes it until
/// the provider answers again.
///
/// A hint is drawn in the muted foreground color, with a space for
/// `padding_left` and `padding_right`; label parts are joined. Tooltips,
/// commands, text edits and `inlayHint/resolve` are not supported.
///
/// The caret at a hint's position is drawn on the side where typing would
/// insert text: after a [`PARAMETER`](InlayHintKind::PARAMETER) hint, which
/// names the argument after it, and before any other hint, such as a type
/// after a variable name.
pub trait InlayHintProvider {
    /// Fetches inlay hints for the specified byte range.
    ///
    /// textDocument/inlayHint
    ///
    /// <https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocument_inlayHint>
    fn inlay_hints(
        &self,
        text: &Rope,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<InlayHint>>>;
}

/// How an inlay hint is drawn when it is a chip: a small label on a rounded box.
#[derive(Clone, Debug)]
pub struct InlayHintChip {
    pub font: Font,
    pub font_size: Pixels,
    pub color: Hsla,
    pub background: Hsla,
    /// The height of the box, and how far below the middle of the row it stands.
    /// The label stays in the middle.
    pub height: Pixels,
    pub lowered: Pixels,
    pub radius: Pixels,
    /// The space between the box and the text on either side of it.
    pub gap: Pixels,
    /// The space before and after the label in its box, and in the box of a type,
    /// which starts with a colon.
    pub padding: (Pixels, Pixels),
    pub type_padding: (Pixels, Pixels),
    /// The box of anything but a type is as wide as makes it take, with its gaps,
    /// the nearest multiple of this. Its label is then in the middle.
    pub column: Option<Pixels>,
}

impl InlayHintChip {
    /// The width a label takes with its box and gaps, and where it starts in the box.
    fn measure(&self, label: &ShapedLine) -> (Pixels, Pixels) {
        let is_type = label.text.starts_with(':');
        let (before, after) = if is_type { self.type_padding } else { self.padding };
        let text = label.width.ceil();
        let width = text + self.gap * 2. + before + after;
        match self.column {
            Some(column) if !is_type => {
                let width = column * (width / column).round();
                let before = ((width - self.gap * 2. - text) / 2.).round();
                (width, before.max(Pixels::ZERO))
            }
            _ => (width, before),
        }
    }

    /// The fragment that draws `label`, still to be placed, and its width.
    pub(crate) fn fragment(
        self: &Rc<Self>,
        label: &SharedString,
        window: &mut Window,
    ) -> (InlineFragment, Pixels) {
        let label: SharedString = label.trim().to_string().into();
        let run = TextRun {
            len: label.len(),
            font: self.font.clone(),
            color: self.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let text = window
            .text_system()
            .shape_line(label, self.font_size, &[run], None);
        let (width, _) = self.measure(&text);
        let fragment = InlineFragment {
            range: 0..0,
            x: Pixels::ZERO,
            width,
            text: Some(text),
            cells: None,
            caret_before: false,
            chip: Some(self.clone()),
        };
        (fragment, width)
    }

    /// Paint the box in the background pass and the label in the other.
    pub(crate) fn paint(
        &self,
        label: &ShapedLine,
        origin: Point<Pixels>,
        row_height: Pixels,
        width: Pixels,
        background: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let top = ((row_height - self.height) / 2.).floor();
        let origin = origin + point(self.gap, top);
        if background {
            let origin = origin + point(Pixels::ZERO, self.lowered);
            let bounds = Bounds::new(origin, size(width - self.gap * 2., self.height));
            window.paint_quad(fill(bounds, self.background).corner_radii(self.radius));
        } else {
            let origin = origin + point(self.measure(label).1, Pixels::ZERO);
            let _ = label.paint(origin, self.height, TextAlign::Left, None, window, cx);
        }
    }
}

/// An inlay hint placed at a byte offset of the text.
///
/// Declared `pub` for the editor's render hook to return it, as `Sealed` is for
/// its bound; the module is private, so it is not part of the public API.
#[derive(Clone, Debug, PartialEq)]
pub struct Inlay {
    pub(crate) offset: usize,
    pub(crate) label: SharedString,
    /// Whether the caret at `offset`, and text typed there, goes before the
    /// hint rather than after it.
    pub(crate) caret_before: bool,
}

/// The inlay hints of the text, and what soft wrap was last told about them.
#[derive(Default)]
pub(crate) struct InlayHints {
    /// Sorted by offset. At one offset, the hints the caret is drawn after come first, so the
    /// caret sits between them and the rest; otherwise they keep the provider's order.
    pub(crate) inlays: Vec<Inlay>,
    /// Bumped whenever `inlays` changes.
    version: usize,
    /// The version, soft wrap setting and font of the widths last given to soft wrap.
    synced: Option<(usize, bool, Font, Pixels)>,
    /// The width of each label in `synced`'s font.
    widths: HashMap<SharedString, Pixels>,
}

impl InlayHints {
    fn set(&mut self, inlays: Vec<Inlay>) {
        self.inlays = inlays;
        self.version += 1;
    }

    /// Move the hints over an edit of `range` into `new_len` bytes.
    pub(crate) fn adjust(&mut self, range: &Range<usize>, new_len: usize) {
        if self.inlays.is_empty() {
            return;
        }
        self.inlays.retain_mut(|inlay| {
            if range.start < inlay.offset && inlay.offset < range.end {
                return false;
            }
            if inlay.offset >= range.end && (inlay.offset > range.start || inlay.caret_before) {
                inlay.offset = inlay.offset - range.len() + new_len;
            }
            true
        });
        // Deleting the text between two hints brings them to one offset.
        self.inlays
            .sort_by_key(|inlay| (inlay.offset, inlay.caret_before));
        self.version += 1;
    }

    /// Move the hints over a sorted, disjoint batch of `(pre_edit_range, inserted_len)` edits.
    pub(crate) fn adjust_batch(&mut self, edits: &[(Range<usize>, usize)]) {
        if self.inlays.is_empty() || edits.is_empty() {
            return;
        }
        if edits.len() == 1 {
            self.adjust(&edits[0].0, edits[0].1);
            return;
        }
        let prefix = crate::input::decorations::prefix_deltas(edits);
        self.inlays.retain_mut(|inlay| {
            let mut ix = edits.partition_point(|(r, _)| {
                r.end < inlay.offset || (!r.is_empty() && r.end == inlay.offset)
            });
            if inlay.caret_before {
                while ix < edits.len()
                    && edits[ix].0.is_empty()
                    && edits[ix].0.start == inlay.offset
                {
                    ix += 1;
                }
            }
            if let Some((r, _)) = edits.get(ix)
                && r.start < inlay.offset
                && inlay.offset < r.end
            {
                return false;
            }
            inlay.offset = inlay.offset.saturating_add_signed(prefix[ix]);
            true
        });
        // Deleting the text between two hints brings them to one offset.
        self.inlays
            .sort_by_key(|inlay| (inlay.offset, inlay.caret_before));
        self.version += 1;
    }

    pub(crate) fn clear(&mut self) {
        if !self.inlays.is_empty() {
            self.set(Vec::new());
        }
    }
}

fn inlays_from_response(text: &Rope, hints: Vec<InlayHint>) -> Vec<Inlay> {
    let mut inlays: Vec<Inlay> = hints
        .into_iter()
        .map(|hint| {
            let mut label = String::new();
            if hint.padding_left == Some(true) {
                label.push(' ');
            }
            match hint.label {
                InlayHintLabel::String(value) => label.push_str(&value),
                InlayHintLabel::LabelParts(parts) => {
                    for part in parts {
                        label.push_str(&part.value);
                    }
                }
            }
            if hint.padding_right == Some(true) {
                label.push(' ');
            }
            Inlay {
                offset: text.position_to_offset(&hint.position),
                // A label is drawn as a single line.
                label: label.replace(['\n', '\r'], " ").into(),
                caret_before: hint.kind != Some(InlayHintKind::PARAMETER),
            }
        })
        .collect();
    inlays.sort_by_key(|inlay| (inlay.offset, inlay.caret_before));
    inlays
}

impl Lsp {
    pub(crate) fn update_inlay_hints(
        &mut self,
        text: &Rope,
        window: &mut Window,
        cx: &mut Context<InputBaseState<EditorMode>>,
    ) {
        let Some(provider) = self.inlay_hint_provider.as_ref() else {
            return;
        };

        let provider = provider.clone();
        let text = text.clone();
        // Fetch the whole document, as `update_semantic_tokens` does, so a
        // scroll never needs a refetch.
        let range = 0..text.len();
        let input_state = cx.entity();

        // debounce timer 100ms
        self._inlay_hint_task = cx.spawn_in(window, async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;

            let task_result = cx
                .update(|window, cx| provider.inlay_hints(&text, range, window, cx))
                .ok();

            if let Some(task) = task_result {
                if let Ok(hints) = task.await {
                    let inlays = inlays_from_response(&text, hints);
                    let _ = input_state.update(cx, |input_state, cx| {
                        if inlays != input_state.extras.lsp.inlay_hints.inlays {
                            input_state.extras.lsp.inlay_hints.set(inlays);
                            cx.notify();
                        }
                    });
                }
            }
        });
    }
}

impl InputBaseState<EditorMode> {
    /// Give soft wrap the width of each inlay hint, so that a row wraps where
    /// its hints are drawn. Worked out again only when the hints, the font or
    /// the soft wrap setting changed.
    pub(crate) fn sync_inlay_hint_widths(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let hints = &mut self.extras.lsp.inlay_hints;
        let key = (hints.version, self.soft_wrap, style.font(), font_size);
        if hints.synced.as_ref() == Some(&key) {
            return;
        }
        if hints
            .synced
            .as_ref()
            .is_none_or(|(_, _, font, size)| (font, *size) != (&key.2, key.3))
        {
            hints.widths.clear();
        }
        hints.synced = Some(key);

        // Without soft wrap, the widths change no row.
        let metrics: Rc<[(Range<usize>, Pixels)]> = if self.soft_wrap {
            let mut widths = HashMap::new();
            let metrics = hints
                .inlays
                .iter()
                .map(|inlay| {
                    let width = *widths.entry(inlay.label.clone()).or_insert_with(|| {
                        hints.widths.get(&inlay.label).copied().unwrap_or_else(|| {
                            window
                                .text_system()
                                .shape_line(
                                    inlay.label.clone(),
                                    font_size,
                                    &[style.to_run(inlay.label.len())],
                                    None,
                                )
                                .width
                        })
                    });
                    (inlay.offset..inlay.offset, width)
                })
                .collect();
            hints.widths = widths;
            metrics
        } else {
            Rc::from([])
        };
        self.display_map.set_inline_metrics(metrics, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{InlayHintLabelPart, Position};

    fn hint(line: u32, character: u32, label: &str, kind: Option<InlayHintKind>) -> InlayHint {
        InlayHint {
            position: Position::new(line, character),
            label: InlayHintLabel::String(label.into()),
            kind,
            text_edits: None,
            tooltip: None,
            padding_left: None,
            padding_right: None,
            data: None,
        }
    }

    fn inlay(offset: usize, label: &str, caret_before: bool) -> Inlay {
        Inlay {
            offset,
            label: label.to_string().into(),
            caret_before,
        }
    }

    #[test]
    fn test_inlays_from_response() {
        let text = Rope::from("let x = 1;\ndraw(10, 20)");
        let mut padded = hint(1, 5, "x:", Some(InlayHintKind::PARAMETER));
        padded.padding_right = Some(true);
        let mut parts = hint(0, 5, "", Some(InlayHintKind::TYPE));
        parts.label = InlayHintLabel::LabelParts(
            [": ", "i32"]
                .into_iter()
                .map(|value| InlayHintLabelPart {
                    value: value.into(),
                    ..Default::default()
                })
                .collect(),
        );

        assert_eq!(
            inlays_from_response(
                &text,
                vec![
                    padded,
                    hint(1, 9, "y:", Some(InlayHintKind::PARAMETER)),
                    parts,
                    hint(0, 5, "line\nbreak", None),
                    hint(0, 5, "p:", Some(InlayHintKind::PARAMETER)),
                ],
            ),
            vec![
                inlay(5, "p:", false),
                inlay(5, ": i32", true),
                inlay(5, "line break", true),
                inlay(16, "x: ", false),
                inlay(20, "y:", false),
            ]
        );
    }

    #[test]
    fn test_adjust_moves_hints_with_their_side() {
        let mut hints = InlayHints::default();
        hints.set(vec![inlay(5, ": i32", true), inlay(16, "x:", false)]);

        // Typing at a hint's offset goes on the side its caret is drawn.
        hints.adjust(&(5..5), 1);
        hints.adjust(&(17..17), 1);
        assert_eq!(
            hints.inlays,
            vec![inlay(6, ": i32", true), inlay(17, "x:", false)]
        );

        // Replacing text that ends at a hint moves it to the end of the new text,
        // and replacing text that starts at a hint leaves it in place.
        hints.adjust(&(2..6), 2);
        hints.adjust(&(17..19), 0);
        assert_eq!(
            hints.inlays,
            vec![inlay(4, ": i32", true), inlay(15, "x:", false)]
        );

        // A hint inside the replaced text goes away with it.
        hints.adjust(&(3..5), 0);
        assert_eq!(hints.inlays, vec![inlay(13, "x:", false)]);
    }

    #[test]
    fn test_adjust_keeps_hints_sorted() {
        let mut hints = InlayHints::default();
        hints.set(vec![inlay(3, ": i32", true), inlay(5, "x:", false)]);
        hints.adjust(&(3..5), 0);
        assert_eq!(
            hints.inlays,
            vec![inlay(3, "x:", false), inlay(3, ": i32", true)]
        );
    }
}
