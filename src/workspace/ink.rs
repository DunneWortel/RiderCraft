//! Colours for files that no language server and no grammar knows.

use gpui_kit::component::input::TextDecoration;

use super::*;
use crate::{http, paint::{Ink, Inks}};

/// What a file is coloured as, by its name.
fn inks(path: &Path, text: &str) -> Option<Inks> {
    http::is_file(path).then(|| http::inks(text))
}

fn color(ink: Ink) -> Hsla {
    let shade = match ink {
        Ink::Keyword => look::KEYWORD,
        Ink::Name => look::MEMBER,
        Ink::Text => look::STRING,
        Ink::Number => look::NUMBER,
        Ink::Comment => look::COMMENT,
        Ink::Variable => look::TYPE,
    };
    shade.rgb().into()
}

impl Workspace {
    /// Colours a file anew, after a change to it.
    pub(super) fn paint(&self, document: &Document, cx: &mut App) {
        let text = document.editor.read(cx).text().clone();
        let plain = document::language(&document.path) == "text";
        let Some(inks) = plain.then(|| inks(&document.path, &text.to_string())).flatten() else { return };
        let inks = inks.into_iter().map(|(range, ink)| {
            TextDecoration::new(range, HighlightStyle { color: Some(color(ink)), ..Default::default() })
        });
        let inks = inks.collect();
        document.editor.update(cx, |editor, cx| document.page.paint(editor, inks, cx));
        if http::is_file(&document.path) {
            let rows = http::read(&text.to_string()).requests.iter().map(|request| request.row).collect();
            document.page.set_runs(rows);
        }
    }
}
