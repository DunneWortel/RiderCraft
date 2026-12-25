//! Colours for files that no language server and no grammar knows.

use gpui_kit::component::input::TextDecoration;

use super::*;
use crate::{database, docker, http, paint::{Ink, Inks}};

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

pub(super) fn colors(inks: Inks) -> Vec<TextDecoration> {
    let one = |(range, ink)| {
        TextDecoration::new(range, HighlightStyle { color: Some(color(ink)), ..Default::default() })
    };
    inks.into_iter().map(one).collect()
}

impl Workspace {
    /// What a file is coloured as, by its name.
    fn inks(&self, path: &Path, text: &str) -> Option<Inks> {
        if database::is_file(path) {
            return Some(database::inks(text, self.databases.used(path).map(|source| source.kind)));
        }
        if docker::is_dockerfile(path) {
            return Some(docker::inks(text));
        }
        http::is_file(path).then(|| http::inks(text))
    }

    /// Colours a file anew, after a change to it.
    pub(super) fn paint(&self, document: &Document, cx: &mut App) {
        let text = document.editor.read(cx).text().clone();
        let plain = document::language(&document.path) == "text";
        let Some(inks) = plain.then(|| self.inks(&document.path, &text.to_string())).flatten() else { return };
        document.page.paint(&document.editor, colors(inks), cx);
        if http::is_file(&document.path) {
            let rows = http::read(&text.to_string()).requests.iter().map(|request| request.row).collect();
            document.page.set_runs(rows);
        }
    }
}
