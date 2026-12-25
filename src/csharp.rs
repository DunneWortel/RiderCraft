//! C#, Razor, F# and C++ in the editor: completion, hover, definitions, colors and
//! diagnostics, answered by the languages' servers.
//!
//! The server counts columns in UTF-16 units and the editor in characters, so
//! every position is converted on its way in and out.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context as _, Result, ensure};
use futures::future::join_all;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{
    CompletionProvider, DefinitionProvider, DocumentRangeSemanticTokensProvider, EditorState,
    HoverProvider, InlayHintProvider, RopeExt as _,
};
use gpui_kit::{App, Task, Window, px};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, Diagnostic, DocumentHighlight, DocumentHighlightKind, Documentation, Hover, InlayHint, InlayHintKind, InlayHintLabel, Location, LocationLink, ParameterLabel,
    Position, SemanticTokenType, SemanticTokens, SemanticTokensLegend, SignatureHelp,
    SignatureInformation, TextEdit,
};
use ropey::Rope;
use serde_json::{Value, json};

use crate::{
    indent::Indent,
    kinds,
    lsp::{self, Client, Language, RAZOR},
    settings::Settings,
    snippets::{self, Expansion},
    unreal,
    workspace::Paused,
};

const MAX_COMPLETIONS: usize = 100;

/// An open file as the server sees it.
pub struct Buffer {
    client: Client,
    uri: String,
    path: PathBuf,
    /// What servers call its language.
    kind: &'static str,
    open: Cell<bool>,
    version: Cell<i32>,
    sent: RefCell<Rope>,
    completions: Rc<RefCell<Option<Completions>>>,
    /// Held by each question for a completion menu that is still out.
    asking: Rc<()>,
    /// The text and cursor that a completion menu, open or on its way, is for.
    completing: RefCell<Option<(Rope, usize)>>,
    /// Set while a debugged program stands still.
    paused: RefCell<Paused>,
    /// What was offered with places to fill in.
    offered: Rc<RefCell<Vec<Expansion>>>,
    /// How formatting indents it.
    pub indent: Cell<Indent>,
}

impl Buffer {
    /// One that was offered and is now in the text.
    pub fn expansion(&self, written: &str) -> Option<Expansion> {
        self.offered.borrow().iter().find(|one| one.text == written).cloned()
    }

    fn is_fsharp(&self) -> bool {
        self.client.language() == Language::FSharp
    }

    fn is_cpp(&self) -> bool {
        self.client.language() == Language::Cpp
    }

    /// Whether the server says what is wrong without being asked.
    fn tells(&self) -> bool {
        self.client.language() != Language::CSharp
    }

    /// Has hovering show values too.
    pub fn show_values(&self, paused: Paused) {
        *self.paused.borrow_mut() = paused;
    }

    pub fn open(client: Client, uri: String, text: &Rope) -> Rc<Self> {
        let path = lsp::path(&uri).unwrap_or_default();
        let kind = Language::of(&path).map_or("csharp", |(_, kind)| kind);
        client.notify(
            "textDocument/didOpen",
            json!({ "textDocument": {
                "uri": uri, "languageId": kind, "version": 1, "text": text.to_string(),
            }}),
        );
        Rc::new(Self {
            client,
            uri,
            path,
            kind,
            open: Cell::new(true),
            version: Cell::new(1),
            sent: RefCell::new(text.clone()),
            completions: Rc::default(),
            asking: Rc::default(),
            completing: RefCell::default(),
            paused: RefCell::default(),
            offered: Rc::default(),
            indent: Cell::default(),
        })
    }

    /// Makes this the source of the editor's language features.
    pub fn attach(self: &Rc<Self>, editor: &mut EditorState) {
        let lsp = editor.lsp_mut();
        lsp.completion_provider = Some(self.clone());
        lsp.hover_provider = Some(self.clone());
        lsp.definition_provider = Some(self.clone());
        lsp.semantic_tokens_provider = Some(self.clone());
        lsp.inlay_hint_provider = Some(self.clone());
        lsp.completion_menu.max_width = px(480.);
        lsp.set_completion_highlighter(Rc::new(|query, item| {
            // After `list.`, the menu's query still starts with the dot.
            let typed = query.trim_start_matches(|c| !is_word(c));
            matched(typed, &item.label).map(|(_, ranges)| ranges).unwrap_or_default()
        }));
    }

    /// Looks at the editor after each change to it. Deleting closes the menu
    /// for good; this tells whether that was backspace inside the word, which
    /// is still being completed.
    pub fn follow(&self, editor: &EditorState) -> bool {
        let (text, cursor) = (editor.text(), editor.cursor());
        let completing = editor.completion_menu_state().open || Rc::strong_count(&self.asking) > 1;
        let old = self.completing.replace(completing.then(|| (text.clone(), cursor)));
        old.is_some_and(|(old, at)| {
            !completing
                && cursor < at
                && old.len() - at == text.len() - cursor
                && old.is_char_boundary(cursor)
                && old.slice(..cursor) == text.slice(..cursor)
                && text.slice(..cursor).chars_at(cursor).reversed().next().is_some_and(|c| c == '.' || is_word(c))
        })
    }

    pub fn close(&self) {
        if self.open.replace(false) {
            self.client.notify("textDocument/didClose", json!({ "textDocument": { "uri": self.uri } }));
        }
    }

    pub fn saved(&self, text: &Rope) {
        self.sync(text);
        self.client.notify("textDocument/didSave", json!({ "textDocument": { "uri": self.uri } }));
    }

    pub fn diagnostics(&self, text: &Rope) -> impl Future<Output = Result<Vec<Diagnostic>>> + use<> {
        self.sync(text);
        let told = self.tells().then(|| self.client.found(&self.path));
        let answer = told.is_none().then(|| self.ask("textDocument/diagnostic", text, json!({})));
        let text = text.clone();
        async move {
            let found = match answer {
                Some(answer) => answer.await?["items"].clone(),
                None => told.unwrap_or_default(),
            };
            let mut found: Vec<Diagnostic> = serde_json::from_value(found)?;
            // They may be about the text before the last change.
            found.retain(|diagnostic| (diagnostic.range.end.line as usize) < text.lines_len());
            for diagnostic in &mut found {
                diagnostic.range = range_from_utf16(&text, diagnostic.range);
            }
            Ok(found)
        }
    }

    /// Where a symbol is used, without its declaration.
    pub fn usages(&self, text: &Rope, offset: usize) -> impl Future<Output = Result<Vec<Location>>> + use<> {
        let params = json!({
            "position": to_utf16(text, offset),
            "context": { "includeDeclaration": false },
        });
        let answer = self.ask("textDocument/references", text, params);
        // Not every server leaves it out.
        let declared = (self.kind != "csharp").then(|| self.ask_at("textDocument/definition", text, offset));
        let cpp = self.is_cpp();
        async move {
            let mut found = serde_json::from_value::<Option<Vec<Location>>>(answer.await?)?.unwrap_or_default();
            if let Some(declared) = declared {
                let declared = locations(declared.await.unwrap_or_default())?;
                found.retain(|one| !declared.iter().any(|at| at.uri == one.uri && at.range.start == one.range.start));
            }
            if cpp {
                found.retain(|one| !lsp::path(one.uri.as_str()).is_some_and(|path| unreal::is_made(&path)));
            }
            Ok(found)
        }
    }

    /// The bytes of the name at `offset`, if it can be renamed.
    pub fn rename_target(
        &self,
        text: &Rope,
        offset: usize,
    ) -> impl Future<Output = Result<Option<Range<usize>>>> + use<> {
        let answer = self.ask_at("textDocument/prepareRename", text, offset);
        // clangd would rename what the engine declares, but only here.
        let declared = self.is_cpp().then(|| self.ask_at("textDocument/definition", text, offset));
        let text = text.clone();
        async move {
            let mut answer = answer.await?;
            if let Some(declared) = declared {
                let mut declared = locations(declared.await?)?.into_iter();
                if declared.any(|at| lsp::path(at.uri.as_str()).is_some_and(|path| unreal::of_engine(&path))) {
                    return Ok(None);
                }
            }
            if !answer["range"].is_null() {
                answer = answer["range"].take();
            }
            let range: Option<lsp_types::Range> = serde_json::from_value(answer)?;
            range.map(|range| to_bytes(&text, range)).transpose()
        }
    }

    /// The edits to each file, or `None` if the server refuses the name.
    pub fn rename(
        &self,
        text: &Rope,
        offset: usize,
        name: &str,
    ) -> impl Future<Output = Result<Option<Edits>>> + use<> {
        let params = json!({ "position": to_utf16(text, offset), "newName": name });
        let answer = self.ask("textDocument/rename", text, params);
        let cpp = self.is_cpp().then(|| self.client.clone());
        async move {
            let mut edits = Edits::read(&answer.await?)?;
            if let Some(client) = cpp {
                // It answers all the same, without the files it has not read.
                ensure!(!client.indexing(), "the project is still being indexed, try again when that is done");
                // The next build makes these again.
                edits.iter_mut().for_each(|edits| edits.files.retain(|(path, _)| !unreal::is_made(path)));
            }
            Ok(edits)
        }
    }

    /// The fixes and refactorings for a place or a selection, each as the
    /// server wrote it.
    pub fn fixes(&self, text: &Rope, range: Range<usize>) -> impl Future<Output = Result<Vec<Value>>> + use<> {
        let range = lsp_types::Range::new(to_utf16(text, range.start), to_utf16(text, range.end));
        // The server for C# finds the diagnostics itself.
        let mut known = if self.tells() { self.client.found(&self.path) } else { json!([]) };
        if let Some(known) = known.as_array_mut() {
            known.retain(|one| {
                let at = serde_json::from_value::<lsp_types::Range>(one["range"].clone());
                at.is_ok_and(|at| at.start <= range.end && range.start <= at.end)
            });
        }
        let params = json!({ "range": range, "context": { "diagnostics": known, "triggerKind": 1 } });
        let answer = self.ask("textDocument/codeAction", text, params);
        async move {
            let mut found = serde_json::from_value::<Option<Vec<Value>>>(answer.await?)?.unwrap_or_default();
            // Once more from each project that shares the file.
            found.dedup_by(|a, b| a["title"] == b["title"]);
            Ok(found)
        }
    }

    /// What one of `fixes` or `choices` changes, or `None` if it cannot be done.
    pub fn fix(&self, text: &Rope, fix: Value) -> impl Future<Output = Result<Option<Edits>>> + use<> {
        self.sync(text);
        // Not part of LSP: Roslyn's own way to fix in more places at once.
        let mut method = if fix["scope"].is_null() { "codeAction/resolve" } else { "codeAction/resolveFixAll" };
        let edit = Some(fix["edit"].clone()).filter(|edit| !edit.is_null());
        // clangd has commands, and asks for the change while it does one.
        let cpp = self.is_cpp().then(|| self.client.clone());
        let mut params = fix;
        if cpp.is_some() {
            method = "workspace/executeCommand";
            params = json!({ "command": params["command"]["command"], "arguments": params["command"]["arguments"] });
        }
        let answer = edit.is_none().then(|| self.client.request(method, params));
        async move {
            match answer {
                Some(answer) if let Some(client) = cpp => {
                    answer.await?;
                    Edits::read(&client.take_edit())
                }
                Some(answer) => Edits::read(&answer.await?["edit"]),
                None => Edits::read(&edit.unwrap_or_default()),
            }
        }
    }

    /// What implements, overrides or derives from the symbol.
    pub fn implementations(
        &self,
        text: &Rope,
        offset: usize,
    ) -> impl Future<Output = Result<Vec<Location>>> + use<> {
        let answer = self.ask_at("textDocument/implementation", text, offset);
        async move { Ok(serde_json::from_value::<Option<_>>(answer.await?)?.unwrap_or_default()) }
    }

    /// Where local variables and parameters stand.
    pub fn locals(&self, text: &Rope) -> impl Future<Output = Result<Vec<Range<usize>>>> + use<> {
        let names = self.client.token_types();
        let range = json!({ "start": to_utf16(text, 0), "end": to_utf16(text, text.len()) });
        // F# says itself what can change, and in C++ most things do.
        let answer = (!self.tells())
            .then(|| self.ask("textDocument/semanticTokens/range", text, json!({ "range": range })));
        let text = text.clone();
        async move {
            let Some(answer) = answer else { return Ok(Vec::new()) };
            let tokens: Option<SemanticTokens> = serde_json::from_value(answer.await?)?;
            let mut at = Position::default();
            let mut found = Vec::new();
            for token in tokens.map(|tokens| tokens.data).unwrap_or_default() {
                at.character = if token.delta_line > 0 { 0 } else { at.character } + token.delta_start;
                at.line += token.delta_line;
                let kind = names.get(token.token_type as usize).map(String::as_str);
                if matches!(kind, Some("variable" | "parameter")) {
                    let end = Position::new(at.line, at.character + token.length);
                    let offset = |at| text.position_to_offset(&from_utf16(&text, at));
                    found.push(offset(at)..offset(end));
                }
            }
            Ok(found)
        }
    }

    /// Every place in the file that is about the symbol at `offset`, and
    /// whether it gets a value there.
    pub fn same(
        &self,
        text: &Rope,
        offset: usize,
    ) -> impl Future<Output = Result<Vec<(Range<usize>, bool)>>> + use<> {
        let answer = self.ask_at("textDocument/documentHighlight", text, offset);
        let text = text.clone();
        async move {
            let found: Option<Vec<DocumentHighlight>> = serde_json::from_value(answer.await?)?;
            let read = |place: DocumentHighlight| {
                let written = place.kind == Some(DocumentHighlightKind::WRITE);
                Ok((to_bytes(&text, place.range)?, written))
            };
            let mut found = found.unwrap_or_default().into_iter().map(read).collect::<Result<Vec<_>>>()?;
            found.sort_by_key(|(place, _)| place.start);
            Ok(found)
        }
    }

    /// Everything declared in the file, as nested `DocumentSymbol`s.
    pub fn members(&self, text: &Rope) -> impl Future<Output = Result<Value>> + use<> {
        let answer = self.ask("textDocument/documentSymbol", text, json!({}));
        let text = text.clone();
        let fsharp = self.is_fsharp();
        async move {
            let mut found = answer.await?;
            if let Some(all) = found.as_array_mut() {
                // Razor has one for the code it generates.
                all.retain(|one| fsharp || one["location"].is_null());
                all.iter_mut().filter(|one| !one["location"].is_null()).for_each(|one| nest(one, &text));
            }
            Ok(found)
        }
    }

    /// The signatures of the call around `offset`.
    pub fn signatures(
        &self,
        text: &Rope,
        offset: usize,
    ) -> impl Future<Output = Result<Option<Signatures>>> + use<> {
        let answer = self.ask_at("textDocument/signatureHelp", text, offset);
        async move { Ok(serde_json::from_value::<Option<_>>(answer.await?)?.and_then(Signatures::read)) }
    }

    pub fn format(&self, text: &Rope) -> impl Future<Output = Result<Vec<TextEdit>>> + use<> {
        // An .editorconfig wins over these.
        let Indent { size, tabs } = self.indent.get();
        let options = json!({ "options": { "tabSize": size, "insertSpaces": !tabs } });
        let answer = self.ask("textDocument/formatting", text, options);
        let old = self.is_fsharp().then(|| text.to_string());
        let styled = |folder: &Path| [".clang-format", "_clang-format"].iter().any(|name| folder.join(name).is_file());
        let plain = self.is_cpp() && !self.path.ancestors().skip(1).any(styled);
        async move {
            ensure!(!plain, "there is no .clang-format that says how");
            let found: Vec<TextEdit> = serde_json::from_value::<Option<_>>(answer.await?)?.unwrap_or_default();
            Ok(match (old, found.as_slice()) {
                // The whole file as one edit would lose the cursor's place.
                (Some(old), [all]) => line_edits(&old, &all.new_text.replace('\r', "")),
                _ => found,
            })
        }
    }

    /// Every request sends the text it is about first: the editor asks before
    /// it announces a change.
    pub fn sync(&self, text: &Rope) {
        if !self.open.get() || *self.sent.borrow() == *text {
            return;
        }
        self.version.set(self.version.get() + 1);
        self.client.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": self.uri, "version": self.version.get() },
                "contentChanges": [{ "text": text.to_string() }],
            }),
        );
        self.sent.replace(text.clone());
    }

    /// What stands at a place in a hierarchy, by the method that starts one.
    pub fn hierarchy(
        &self,
        method: &str,
        text: &Rope,
        offset: usize,
    ) -> impl Future<Output = Result<Value>> + use<> {
        self.ask_at(method, text, offset)
    }

    fn ask(
        &self,
        method: &str,
        text: &Rope,
        mut params: Value,
    ) -> impl Future<Output = Result<Value>> + use<> {
        self.sync(text);
        params["textDocument"] = json!({ "uri": self.uri });
        let answer = self.open.get().then(|| self.client.request(method, params));
        async move {
            ensure!(answer.is_some(), "the file is closed");
            answer.unwrap().await
        }
    }

    fn ask_at(
        &self,
        method: &str,
        text: &Rope,
        offset: usize,
    ) -> impl Future<Output = Result<Value>> + use<> {
        self.ask(method, text, json!({ "position": to_utf16(text, offset) }))
    }
}

/// A name in a menu as it is written: clangd leaves room for a mark before it.
fn unmarked(mut item: Value) -> Value {
    if let Some(label) = item["label"].as_str().map(|label| label.trim_start().to_string()) {
        item["label"] = label.into();
    }
    item
}

/// Reads one place or a list of them.
fn locations(answer: Value) -> Result<Vec<Location>> {
    Ok(match answer {
        Value::Null => Vec::new(),
        Value::Array(_) => serde_json::from_value(answer)?,
        one => vec![serde_json::from_value(one)?],
    })
}

/// Turns LSP's `SymbolInformation` into its `DocumentSymbol`, with the name
/// looked up in the text.
fn nest(symbol: &mut Value, text: &Rope) {
    let range = symbol["location"]["range"].clone();
    symbol["range"] = range.clone();
    symbol["selectionRange"] = range.clone();
    let Ok(range) = serde_json::from_value::<lsp_types::Range>(range) else { return };
    let Ok(bytes) = to_bytes(text, range) else { return };
    let name = symbol["name"].as_str().unwrap_or_default();
    let code = text.slice(bytes.clone()).to_string();
    let found = code.match_indices(name).map(|(at, _)| at).find(|at| {
        let after = code[at + name.len()..].chars().next();
        !code[..*at].ends_with(is_word) && !after.is_some_and(is_word)
    });
    if let Some(at) = found.filter(|_| !name.is_empty()) {
        let (start, end) = (bytes.start + at, bytes.start + at + name.len());
        symbol["selectionRange"] = json!({ "start": to_utf16(text, start), "end": to_utf16(text, end) });
    }
}

/// The lines that differ between two texts, as edits to the old one.
pub fn line_edits(old: &str, new: &str) -> Vec<TextEdit> {
    let diff = similar::TextDiff::from_lines(old, new);
    let text = Rope::from_str(old);
    let (before, after) = (diff.old_slices(), diff.new_slices());
    let starts: Vec<usize> = std::iter::once(0)
        .chain(before.iter().scan(0, |at, line| {
            *at += line.len();
            Some(*at)
        }))
        .collect();
    diff.ops()
        .iter()
        .filter(|op| op.tag() != similar::DiffTag::Equal)
        .map(|op| {
            let range = op.old_range();
            let range = lsp_types::Range::new(to_utf16(&text, starts[range.start]), to_utf16(&text, starts[range.end]));
            TextEdit::new(range, after[op.new_range()].concat())
        })
        .collect()
}

/// What can be called at a place.
#[derive(Clone, Debug, PartialEq)]
pub struct Signatures {
    /// Never empty.
    pub list: Vec<Signature>,
    pub selected: usize,
    /// The one being typed, which may be more than a signature has.
    pub parameter: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Signature {
    pub label: String,
    pub about: String,
    pub parameters: Vec<Parameter>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Parameter {
    /// Its name in the label, in bytes.
    pub range: Range<usize>,
    pub about: String,
    /// Takes all further arguments too.
    rest: bool,
}

impl Signatures {
    fn read(help: SignatureHelp) -> Option<Self> {
        let list: Vec<_> = help.signatures.into_iter().map(Signature::read).collect();
        let selected = help.active_signature.unwrap_or(0) as usize;
        (!list.is_empty()).then(|| Self {
            selected: selected.min(list.len() - 1),
            list,
            parameter: help.active_parameter.unwrap_or(0) as usize,
        })
    }
}

impl Signature {
    fn read(signature: SignatureInformation) -> Self {
        let words = |text: Option<Documentation>| match text {
            Some(Documentation::String(text)) => text,
            Some(Documentation::MarkupContent(text)) => text.value,
            None => String::new(),
        };
        let label = signature.label;
        // The server only names them. From the end, because a parameter can
        // be called like something before the list.
        let mut parameters = Vec::new();
        let mut end = label.len();
        for parameter in signature.parameters.unwrap_or_default().into_iter().rev() {
            let range = match &parameter.label {
                ParameterLabel::Simple(name) => find_name(&label[..end], name, &label[end..]).unwrap_or(0..0),
                ParameterLabel::LabelOffsets([start, end]) => {
                    let text = Rope::from_str(&label);
                    let byte = |at: u32| text.utf16_to_byte_idx((at as usize).min(text.len_utf16()));
                    byte(*start)..byte(*end)
                }
            };
            if !range.is_empty() {
                end = range.start;
            }
            parameters.push(Parameter { range, about: words(parameter.documentation), rest: false });
        }
        parameters.reverse();
        let before = parameters.iter().rev().nth(1).map_or(0, |parameter| parameter.range.end);
        if let Some(last) = parameters.last_mut() {
            last.rest = label.get(before..last.range.start).is_some_and(|kind| kind.contains("params "));
        }
        Self { label, about: words(signature.documentation), parameters }
    }

    pub fn parameter(&self, index: usize) -> Option<&Parameter> {
        self.parameters.get(index).or_else(|| self.parameters.last().filter(|last| last.rest))
    }
}

/// The last place where `text` declares a parameter called `name`; `after`
/// is what follows `text`.
fn find_name(text: &str, name: &str, after: &str) -> Option<Range<usize>> {
    let found = text.rmatch_indices(name).find(|(at, _)| {
        let mut next = text[at + name.len()..].chars().chain(after.chars());
        let ends = match next.next() {
            Some(' ') => next.next() == Some('='),
            next => next.is_some_and(|c| ",)]>".contains(c)),
        };
        ends && !text[..*at].chars().next_back().is_some_and(|c| is_word(c) || c == '.')
    });
    found.map(|(at, _)| at..at + name.len())
}

/// Changes to several files.
#[derive(Debug, Default, PartialEq)]
pub struct Edits {
    pub files: Vec<(PathBuf, Vec<TextEdit>)>,
    /// Those of `files` that are not there yet.
    pub new: Vec<PathBuf>,
    /// Files that get another path, after their text has changed.
    pub moves: Vec<(PathBuf, PathBuf)>,
    pub gone: Vec<PathBuf>,
}

impl Edits {
    /// Reads LSP's `WorkspaceEdit`. `None` if it changes nothing.
    fn read(edit: &Value) -> Result<Option<Self>> {
        if edit.is_null() {
            return Ok(None);
        }
        // One file can come more than once, as a part of several projects.
        let mut files = BTreeMap::<PathBuf, Vec<TextEdit>>::new();
        let (mut new, mut gone) = (Vec::new(), Vec::new());
        let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
        let read = |uri: &Value| {
            let uri = uri.as_str().context("a change without a file")?;
            lsp::path(uri).with_context(|| format!("{uri} is not a file"))
        };
        // The older form has a list for each file.
        let older = |all: &serde_json::Map<String, Value>| {
            all.iter().map(|(uri, edits)| json!({ "textDocument": { "uri": uri }, "edits": edits })).collect()
        };
        let changes = edit["documentChanges"].as_array().cloned().or_else(|| edit["changes"].as_object().map(older));
        for change in &changes.context("an answer without changes")? {
            // What comes after a move calls the file by its new name.
            let first = |path: PathBuf, moves: &[(PathBuf, PathBuf)]| {
                moves.iter().find(|(_, to)| *to == path).map(|(from, _)| from.clone()).unwrap_or(path)
            };
            match change["kind"].as_str() {
                None => {
                    let path = first(read(&change["textDocument"]["uri"])?, &moves);
                    let edits = serde_json::from_value::<Vec<TextEdit>>(change["edits"].clone())?;
                    files.entry(path).or_default().extend(edits);
                }
                Some("create") => {
                    let path = read(&change["uri"])?;
                    files.entry(path.clone()).or_default();
                    new.push(path);
                }
                Some("rename") => {
                    let from = first(read(&change["oldUri"])?, &moves);
                    let to = read(&change["newUri"])?;
                    ensure!(!new.contains(&from), "a new file that moves at once");
                    moves.retain(|(old, _)| *old != from);
                    if from != to {
                        moves.push((from, to));
                    }
                }
                Some("delete") => gone.push(first(read(&change["uri"])?, &moves)),
                Some(kind) => anyhow::bail!("the server wants to {kind} a file, which is not supported"),
            }
        }
        files.retain(|path, edits| (!edits.is_empty() || new.contains(path)) && !gone.contains(path));
        moves.retain(|(from, _)| !gone.contains(from));
        for list in [&mut new, &mut gone] {
            list.sort();
            list.dedup();
        }
        new.retain(|path| files.contains_key(path));
        if files.is_empty() && moves.is_empty() && gone.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self { files: files.into_iter().collect(), new, moves, gone }))
    }
}

/// What to choose from before a fix can be done, if anything: Roslyn nests
/// some fixes, and asks where to apply a "Fix All".
pub fn choices(fix: &Value) -> Vec<Value> {
    let details = &fix["command"]["arguments"][0];
    match fix["command"]["command"].as_str() {
        Some("roslyn.client.nestedCodeAction") => {
            let mut nested = details["NestedCodeActions"].as_array().cloned().unwrap_or_default();
            for fix in &mut nested {
                // "in Source" alone does not say what it does there.
                let path = fix["data"]["CodeActionPath"].as_array().into_iter().flatten().skip(1);
                let path: Vec<&str> = path.filter_map(Value::as_str).collect();
                if !path.is_empty() {
                    let all = fix["title"].as_str().is_some_and(|title| title.starts_with("Fix All: "));
                    fix["title"] = format!("{}{}", if all { "Fix All: " } else { "" }, path.join(": ")).into();
                }
            }
            nested
        }
        Some("roslyn.client.fixAllCodeAction") => {
            let known = details["FixAllFlavors"].as_array();
            let scopes = [
                ("ContainingMember", "In this member"),
                ("ContainingType", "In this type"),
                ("Document", "In this file"),
                ("Project", "In this project"),
                ("Solution", "In the solution"),
            ];
            let offered = scopes.into_iter().filter(|(scope, _)| known.is_some_and(|k| k.iter().any(|k| k == scope)));
            offered.map(|(scope, title)| json!({ "title": title, "data": fix["data"], "scope": scope })).collect()
        }
        _ => Vec::new(),
    }
}

impl CompletionProvider for Buffer {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let word: usize =
            text.slice(..offset).chars_at(offset).reversed().take_while(|c| is_word(*c)).map(char::len_utf8).sum();
        let start = offset - word;
        let typed = text.slice(start..offset).to_string();
        if typed.starts_with(|c: char| c.is_ascii_digit()) {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        }
        let asked = trigger.trigger_kind == CompletionTriggerKind::INVOKED;
        if !asked
            && let Some(known) = &*self.completions.borrow()
            && known.covers(text, start, &typed)
        {
            return Task::ready(Ok(CompletionResponse::Array(known.menu(text, offset))));
        }
        let context = match text.slice(..start).chars_at(start).reversed().next() {
            Some('.') if typed.is_empty() && !asked => json!({ "triggerKind": 2, "triggerCharacter": "." }),
            // clangd looks itself whether it is `->` or `::`.
            Some(c @ ('>' | ':')) if typed.is_empty() && !asked && self.is_cpp() => {
                json!({ "triggerKind": 2, "triggerCharacter": c.to_string() })
            }
            Some(c) if typed.is_empty() && !asked && self.kind == RAZOR => {
                json!({ "triggerKind": 2, "triggerCharacter": c.to_string() })
            }
            _ => json!({ "triggerKind": 1 }),
        };
        let params = json!({ "position": to_utf16(text, offset), "context": context });
        let answer = self.ask("textDocument/completion", text, params);
        let (client, store, text) = (self.client.clone(), self.completions.clone(), text.clone());
        let asking = self.asking.clone();
        let offered = self.offered.clone();
        let mut templates = Vec::new();
        if self.kind == "csharp" {
            let file = self.path.file_stem().unwrap_or_default().to_string_lossy();
            let source: String = text.slice(..start).into();
            templates = snippets::offered(&Settings::of(cx).snippets, &source, start, &file);
        }
        cx.spawn(async move |_| {
            let _asking = asking;
            let list = answer.await?;
            let mut found = Completions {
                before: text.slice(..start).into(),
                typed,
                complete: list["isIncomplete"] == false,
                edit_start: match serde_json::from_value(list["itemDefaults"]["editRange"]["start"].clone()) {
                    Ok(at) => text.position_to_offset(&from_utf16(&text, at)),
                    Err(_) => start,
                },
                items: Vec::new(),
            };
            let data = &list["itemDefaults"]["data"];
            let items = list["items"].as_array().or(list.as_array()).cloned().unwrap_or_default();
            let items = items.into_iter().map(unmarked);
            // An item that changes nothing has an edit that must be asked for,
            // as with `override`. Those lists are short.
            let now = text.slice(found.edit_start.min(offset)..offset).to_string();
            let (unfinished, ready): (Vec<_>, Vec<_>) = items.partition(|item| {
                let text = &item["textEditText"];
                *text == "" || *text == *now && item["label"] != *now
            });
            let mut expansions = Vec::new();
            found.items.extend(ready.iter().filter_map(|item| {
                let mut one = Completion::read(item)?;
                if let Ok(at) = serde_json::from_value::<Position>(item["textEdit"]["range"]["start"].clone())
                    && (at.line as usize) < text.lines_len()
                {
                    one.start = Some(text.position_to_offset(&from_utf16(&text, at)));
                    one.from = one.start;
                }
                if item["insertTextFormat"] == 2 {
                    let written = snippets::fill_in(&one.name, &one.text);
                    one.text.clone_from(&written.text);
                    expansions.push(written);
                }
                Some(one)
            }));
            if found.items.iter().any(|item| item.kind == Some(CompletionItemKind::VARIABLE)) {
                let parameters = kinds::parameters(&text.to_string(), offset);
                for item in &mut found.items {
                    if item.kind == Some(CompletionItemKind::VARIABLE) && parameters.contains(&item.name) {
                        item.kind = kinds::parameter();
                    }
                }
            }
            offered.replace(expansions);
            let edits = unfinished.into_iter().take(MAX_COMPLETIONS).map(|mut item| {
                if item["data"].is_null() {
                    item["data"] = data.clone();
                }
                client.request("completionItem/resolve", item)
            });
            for item in join_all(edits).await.into_iter().flatten() {
                found.items.extend(Completion::read_resolved(&item, &text));
            }
            found.items.extend(templates.into_iter().map(|one| Completion {
                label: one.name.clone(),
                name: one.name,
                text: one.text,
                start: Some(start),
                from: None,
                detail: Some(one.about),
                kind: Some(CompletionItemKind::SNIPPET),
                template: true,
            }));
            let menu = found.menu(&text, offset);
            store.replace(Some(found));
            Ok(CompletionResponse::Array(menu))
        })
    }

    fn is_completion_trigger(&self, _: usize, typed: &str, cx: &mut App) -> bool {
        if !Settings::of(cx).complete {
            return false;
        }
        let mut typed = typed.chars();
        let more = match self.kind {
            RAZOR => "<@:/ \"",
            _ if self.is_cpp() => ">:",
            _ => "",
        };
        matches!((typed.next(), typed.next()), (Some(c), None) if c == '.' || is_word(c) || more.contains(c))
    }
}

/// The server's list for one word, kept so that typing on filters it here.
struct Completions {
    before: Rope,
    typed: String,
    complete: bool,
    edit_start: usize,
    items: Vec<Completion>,
}

struct Completion {
    label: String,
    /// What typing is matched against.
    name: String,
    text: String,
    /// Where the edit starts, when that is not at the word.
    start: Option<usize>,
    /// Where the typed part starts that it is matched against, likewise.
    from: Option<usize>,
    detail: Option<String>,
    kind: Option<CompletionItemKind>,
    /// A live template, which is only offered for the start of its name.
    template: bool,
}

impl Completions {
    fn covers(&self, text: &Rope, start: usize, typed: &str) -> bool {
        self.complete
            && typed.starts_with(&self.typed)
            && self.before.len() == start
            && text.slice(..start) == self.before
    }

    fn menu(&self, text: &Rope, offset: usize) -> Vec<CompletionItem> {
        let typed = text.slice(self.edit_start.min(offset)..offset).to_string();
        let fits = |item: &Completion| match item.from {
            Some(from) => matched(&text.slice(from.min(offset)..offset).to_string(), &item.name),
            None => matched(&typed, &item.name),
        };
        let mut found: Vec<_> = self.items.iter().filter_map(|item| Some((fits(item)?.0, item))).collect();
        found.retain(|(rank, item)| !item.template || !typed.is_empty() && *rank <= 2);
        // Stable, so the server's order holds among equals. A template comes
        // before the keyword that it is called like.
        found.sort_by_key(|(rank, item)| (*rank, *rank > 0 || !item.template));
        found.truncate(MAX_COMPLETIONS);
        let end = text.offset_to_position(offset);
        found
            .into_iter()
            .map(|(_, item)| CompletionItem {
                label: item.label.clone(),
                detail: item.detail.clone(),
                kind: item.kind,
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: lsp_types::Range {
                        start: text.offset_to_position(item.start.unwrap_or(self.edit_start)),
                        end,
                    },
                    new_text: item.text.clone(),
                })),
                ..Default::default()
            })
            .collect()
    }
}

impl Completion {
    fn read(item: &Value) -> Option<Self> {
        let string = |value: &Value| value.as_str().map(str::to_string);
        let label = string(&item["label"])?;
        Some(Self {
            name: string(&item["filterText"]).unwrap_or_else(|| label.clone()),
            text: string(&item["textEdit"]["newText"])
                .or_else(|| string(&item["textEditText"]))
                .or_else(|| string(&item["insertText"]))
                .unwrap_or_else(|| label.clone()),
            start: None,
            from: None,
            kind: kinds::read(item),
            template: false,
            detail: string(&item["labelDetails"]["description"]).or_else(|| string(&item["detail"])),
            label,
        })
    }

    /// Roslyn puts larger edits into a command for the client to carry out.
    fn read_resolved(item: &Value, text: &Rope) -> Option<Self> {
        let edit = &item["command"]["arguments"][1];
        let edit: TextEdit = serde_json::from_value(edit.clone()).ok()?;
        Some(Self {
            text: edit.new_text.replace("\r\n", "\n").trim_end_matches('\r').to_string(),
            start: Some(text.position_to_offset(&from_utf16(text, edit.range.start))),
            ..Self::read(item)?
        })
    }
}

/// The variable, or chain of members, that ends with the name at `offset`.
fn expression_at(text: &Rope, offset: usize) -> Option<String> {
    let at = text.offset_to_position(offset);
    let line = text.slice_line(at.line as usize).to_string();
    let chars: Vec<char> = line.chars().collect();
    let name = |c: &char| c.is_alphanumeric() || *c == '_';
    let at = at.character as usize;
    let end = at + chars.get(at..)?.iter().take_while(|c| name(c)).count();
    let start = chars[..end].iter().rposition(|c| !name(c) && *c != '.').map_or(0, |i| i + 1);
    let found: String = chars[start..end].iter().collect();
    let first = found.chars().next()?;
    // What follows a `.` here is a member of something longer.
    (first.is_alphabetic() || first == '_').then_some(found)
}

/// Whether a text holds only the marks around code, as the server answers for a brace.
fn says_nothing(text: &str) -> bool {
    !text.lines().any(|line| !line.starts_with("```") && line.contains(char::is_alphanumeric))
}

/// The parts of an answer to hovering in the older form as one text.
fn joined(parts: &[Value]) -> String {
    let parts = parts.iter().map(|part| match (part["language"].as_str(), part["value"].as_str()) {
        (Some(language), Some(code)) => format!("```{language}\n{}\n```", code.trim()),
        _ => {
            let text = part.as_str().or(part["value"].as_str()).unwrap_or_default().replace('\r', "");
            // Links that only another editor can follow.
            let lines = text.lines().filter(|line| !line.contains("href='command:") && line.trim() != "**Description**");
            lines.collect::<Vec<_>>().join("\n").trim().to_string()
        }
    });
    parts.filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n")
}

impl HoverProvider for Buffer {
    fn hover(&self, text: &Rope, offset: usize, window: &mut Window, cx: &mut App) -> Task<Result<Option<Hover>>> {
        let paused = self.paused.borrow().borrow().clone();
        // Values of a program that stands still show without it too.
        let docs = Settings::of(cx).docs;
        if !docs && paused.is_none() {
            return Task::ready(Ok(None));
        }
        let answer = docs.then(|| self.ask_at("textDocument/hover", text, offset));
        let expression = expression_at(text, offset);
        let (text, cpp) = (text.clone(), self.is_cpp());
        window.spawn(cx, async move |cx| {
            // Not everything that looks like a variable has a value.
            let mut value = None;
            if let (Some((client, frame)), Some(expression)) = (paused, expression) {
                value = client.evaluate(frame, &expression).await.ok();
            }
            let mut answer = match answer {
                Some(answer) => answer.await?,
                None => Value::Null,
            };
            // The popup would be drawn over a dialog opened since.
            if cx.update(|window, cx| window.has_active_dialog(cx))? {
                return Ok(None);
            }
            if let Some(parts) = answer["contents"].as_array() {
                answer["contents"] = json!({ "kind": "markdown", "value": joined(parts) });
            }
            if let Some(value) = answer["contents"]["value"].as_str() {
                answer["contents"]["value"] = value.replace("\r\n", "\n").trim().into();
            }
            if let Some(found) = value {
                let known = answer["contents"]["value"].as_str().unwrap_or_default();
                let shown = format!("```{}\n{} = {}\n```\n\n{known}", if cpp { "cpp" } else { "csharp" }, found.name, found.value);
                answer["contents"] = json!({ "kind": "markdown", "value": shown });
            }
            if answer["contents"]["value"].as_str().is_some_and(says_nothing) {
                return Ok(None);
            }
            let mut hover: Option<Hover> = serde_json::from_value(answer)?;
            if let Some(range) = hover.as_mut().and_then(|hover| hover.range.as_mut()) {
                *range = range_from_utf16(&text, *range);
            }
            Ok(hover)
        })
    }
}

impl DefinitionProvider for Buffer {
    /// The target's range stays in UTF-16 columns: its file may not be open.
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<LocationLink>>> {
        let answer = self.ask_at("textDocument/definition", text, offset);
        cx.spawn(async move |_| {
            let found = locations(answer.await?)?;
            let link = |to: Location| LocationLink {
                origin_selection_range: None,
                target_uri: to.uri,
                target_range: to.range,
                target_selection_range: to.range,
            };
            Ok(found.into_iter().map(link).collect())
        })
    }
}

impl InlayHintProvider for Buffer {
    fn inlay_hints(
        &self,
        text: &Rope,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<InlayHint>>> {
        let settings = Settings::of(cx);
        let (names, types) = (settings.hints, settings.type_hints);
        if !names && !types {
            return Task::ready(Ok(Vec::new()));
        }
        let params = json!({
            "range": { "start": to_utf16(text, range.start), "end": to_utf16(text, range.end) },
        });
        let answer = self.ask("textDocument/inlayHint", text, params);
        let text = text.clone();
        cx.spawn(async move |_| {
            let found = serde_json::from_value::<Option<Vec<InlayHint>>>(answer.await?)?;
            let mut found = found.unwrap_or_default();
            found.retain(|hint| if hint.kind == Some(InlayHintKind::TYPE) { types } else { names });
            for hint in &mut found {
                hint.position = from_utf16(&text, hint.position);
            }
            found.retain_mut(|hint| tells(&text, hint));
            for hint in &mut found {
                // The boxes have space around them already.
                (hint.padding_left, hint.padding_right) = (None, None);
            }
            Ok(found)
        })
    }
}

impl DocumentRangeSemanticTokensProvider for Buffer {
    fn legend(&self) -> SemanticTokensLegend {
        let names = self.client.token_types();
        SemanticTokensLegend {
            token_types: names.iter().map(|name| SemanticTokenType::new(style(name))).collect(),
            token_modifiers: Vec::new(),
        }
    }

    fn semantic_tokens(
        &self,
        text: &Rope,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<SemanticTokens>> {
        let range = json!({ "start": to_utf16(text, range.start), "end": to_utf16(text, range.end) });
        // clangd only tells about a whole file.
        let answer = match self.is_cpp() {
            true => self.ask("textDocument/semanticTokens/full", text, json!({})),
            false => self.ask("textDocument/semanticTokens/range", text, json!({ "range": range })),
        };
        cx.spawn(async move |_| Ok(serde_json::from_value(answer.await?)?))
    }
}

/// Whether a hint says more than the code does, going by when Rider has one.
/// Types move from before a name to after it.
fn tells(text: &Rope, hint: &mut InlayHint) -> bool {
    let offset = text.position_to_offset(&hint.position);
    let rest = text.slice(offset..text.len()).chars().take_while(|c| *c != '\n').collect::<String>();
    let word = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
    let label = match &hint.label {
        InlayHintLabel::String(label) => label.clone(),
        InlayHintLabel::LabelParts(parts) => parts.iter().map(|part| part.value.as_str()).collect(),
    };
    // F# puts them after the name itself.
    if hint.kind == Some(InlayHintKind::TYPE) && label.trim_start().starts_with(':') {
        let value = rest.trim_start().trim_start_matches('=').trim_start();
        hint.label = InlayHintLabel::String(label.trim().replacen(": ", ":", 1));
        return !value.starts_with(|c: char| c.is_ascii_digit() || "\"'$@".contains(c));
    }
    if hint.kind == Some(InlayHintKind::TYPE) {
        // The value may show its type.
        let value = rest[word..].trim_start().trim_start_matches('=').trim_start();
        let plain = value.starts_with(|c: char| c.is_ascii_digit() || "\"'$@(".contains(c));
        hint.position.character += rest[..word].chars().count() as u32;
        hint.label = InlayHintLabel::String(format!(":{}", label.trim()));
        return word > 0 && !plain && !value.starts_with("new ");
    }
    let name = label.trim().trim_end_matches(':');
    // One name has to speak for itself, and these say nothing.
    let named = word == rest.trim_end().len() || rest[word..].starts_with([',', ')']);
    let plain = rest.starts_with(|c: char| c.is_ascii_digit());
    let known = ["true", "false", "null"].contains(&&rest[..word]);
    let dull = ["value", "action", "func", "function", "selector", "predicate", "format", "count", "template"];
    let line = text.slice_line(hint.position.line as usize).to_string();
    let before = line.chars().take(hint.position.character as usize).collect::<String>();
    let range = ["Range(", "Repeat("].iter().any(|call| before.ends_with(call));
    (plain || known || !named) && !dull.contains(&name) && !range
}

/// The theme's name for a kind of token; empty leaves the color to the
/// syntax highlighter, which already knows strings and comments. It takes
/// `int` for a type like any other, so keywords are named here.
fn style(token: &str) -> &'static str {
    match token {
        "class" | "struct" | "interface" | "enum" | "delegate" | "recordClass" | "recordStruct"
        | "typeParameter" | "type" | "concept" => "type",
        "method" | "function" | "extensionMethod" => "function",
        "field" | "property" | "event" => "property",
        "keyword" | "controlKeyword" | "cexpr" => "keyword",
        "member" => "function",
        "constant" | "macro" => "constant",
        // A name that the theme has for bold ones.
        "enumMember" => "primary",
        "parameter" | "variable" | "namespace" => "variable",
        _ => "",
    }
}

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// How well `typed` fits `name`, best first, and the bytes of `name` it hit:
/// exact, prefix, prefix in another case, word starts (`wl` for `WriteLine`),
/// then anywhere inside.
pub fn matched(typed: &str, name: &str) -> Option<(u8, Vec<Range<usize>>)> {
    if typed.is_empty() {
        return Some((1, Vec::new()));
    }
    if name.starts_with(typed) {
        return Some((u8::from(name != typed), vec![0..typed.len()]));
    }
    let letters: Vec<(usize, char)> = name.char_indices().collect();
    let typed: Vec<char> = typed.chars().collect();
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let run = |at: usize| {
        letters.len() - at >= typed.len() && letters[at..].iter().zip(&typed).all(|(l, t)| same(l.1, *t))
    };
    let bytes = |hits: Vec<usize>| {
        hits.into_iter().map(|i| letters[i].0..letters[i].0 + letters[i].1.len_utf8()).collect()
    };
    if run(0) {
        return Some((2, bytes((0..typed.len()).collect())));
    }
    let starts_word = |i: usize| {
        i == 0
            || !is_word(letters[i - 1].1)
            || letters[i - 1].1 == '_'
            || letters[i].1.is_uppercase() && !letters[i - 1].1.is_uppercase()
    };
    if let Some(hits) = words(&typed, letters.len(), &|i, c| same(letters[i].1, c), &starts_word, 0) {
        return Some((3, bytes(hits)));
    }
    let at = (0..letters.len()).find(|at| run(*at))?;
    Some((4, bytes((at..at + typed.len()).collect())))
}

/// Matches each character to the next letter, or to the start of a later word.
fn words(
    typed: &[char],
    len: usize,
    same: &impl Fn(usize, char) -> bool,
    starts_word: &impl Fn(usize) -> bool,
    from: usize,
) -> Option<Vec<usize>> {
    let Some((first, rest)) = typed.split_first() else {
        return Some(Vec::new());
    };
    (from..len).filter(|i| (*i == from && from > 0 || starts_word(*i)) && same(*i, *first)).find_map(|i| {
        let mut hits = words(rest, len, same, starts_word, i + 1)?;
        hits.insert(0, i);
        Some(hits)
    })
}

pub fn to_utf16(text: &Rope, offset: usize) -> Position {
    let at = text.offset_to_point(offset);
    Position::new(at.row as u32, text.slice_line(at.row).byte_to_utf16_idx(at.column) as u32)
}

pub fn from_utf16(text: &Rope, at: Position) -> Position {
    let line = text.slice_line(at.line as usize);
    let column = line.utf16_to_byte_idx((at.character as usize).min(line.len_utf16()));
    Position::new(at.line, line.slice(..column).chars().count() as u32)
}

/// Gives something like "; expected", which points between two characters, a
/// character to underline.
pub fn visible(mut diagnostic: Diagnostic) -> Diagnostic {
    let range = &mut diagnostic.range;
    if range.start == range.end {
        match range.start.character.checked_sub(1) {
            Some(before) => range.start.character = before,
            None => range.end.character += 1,
        }
    }
    diagnostic
}

/// Bytes of a text and what replaces them.
pub type Change = (Range<usize>, String);

fn to_bytes(text: &Rope, range: lsp_types::Range) -> Result<Range<usize>> {
    ensure!((range.end.line as usize) < text.lines_len(), "the server sees another version of the file");
    let at = |at| text.position_to_offset(&from_utf16(text, at));
    let range = at(range.start)..at(range.end);
    ensure!(range.start <= range.end, "a range that ends before it starts");
    Ok(range)
}

/// Reads the server's edits, in the order of the text.
pub fn changes(text: &Rope, edits: &[TextEdit]) -> Result<Vec<Change>> {
    // C# also ends lines at these, the editor does not: every line number
    // after one would be off.
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let odd = matches!(c, '\u{85}' | '\u{2028}' | '\u{2029}') || c == '\r' && chars.peek() != Some(&'\n');
        ensure!(!odd, "the file has unusual line endings");
    }
    let mut changes = Vec::with_capacity(edits.len());
    for edit in edits {
        // The server may use \r\n, and leave out the half that is already
        // there.
        changes.push((to_bytes(text, edit.range)?, edit.new_text.replace('\r', "")));
    }
    changes.sort_by_key(|(range, _)| (range.start, range.end));
    // A file that several projects share can get the same edit from each.
    changes.dedup();
    let apart = changes.windows(2).all(|pair| pair[0].0.end <= pair[1].0.start);
    ensure!(apart, "the server's edits overlap");
    Ok(changes)
}

pub fn apply(text: &str, changes: &[Change]) -> String {
    let (mut out, mut from) = (String::with_capacity(text.len()), 0);
    for (range, new) in changes {
        out.push_str(&text[from..range.start]);
        out.push_str(new);
        from = range.end;
    }
    out + &text[from..]
}

/// Where the text at `offset` ends up.
pub fn moved(changes: &[Change], offset: usize) -> usize {
    let mut now = offset;
    for (range, new) in changes.iter().rev() {
        if range.end <= offset {
            now = now - range.len() + new.len();
        } else if range.start < offset {
            // Inside of what is replaced.
            now = range.start + floor(new, offset - range.start);
        }
    }
    now
}

pub fn floor(text: &str, at: usize) -> usize {
    (0..=at.min(text.len())).rev().find(|at| text.is_char_boundary(*at)).unwrap_or(0)
}

/// The same with the editor's positions.
pub fn to_editor(text: &Rope, changes: &[Change]) -> Vec<TextEdit> {
    let at = |offset| text.offset_to_position(offset);
    let edit = |(range, new): &Change| {
        TextEdit::new(lsp_types::Range::new(at(range.start), at(range.end)), new.clone())
    };
    changes.iter().map(edit).collect()
}

/// The name that `offset` touches.
pub fn name_at(text: &Rope, offset: usize) -> String {
    let before: Vec<char> =
        text.slice(..offset).chars_at(offset).reversed().take_while(|c| is_word(*c)).collect();
    before.into_iter().rev().chain(text.slice(offset..).chars().take_while(|c| is_word(*c))).collect()
}

/// The line where `range` starts, as it is listed, and the bytes of it that
/// are in the range.
pub fn line_of(text: &Rope, range: lsp_types::Range) -> (String, Range<usize>) {
    let line = text.slice_line(range.start.line as usize);
    let byte = |column: u32| line.utf16_to_byte_idx((column as usize).min(line.len_utf16()));
    let start = byte(range.start.character);
    let end = match range.end {
        // Only a place: take the name there.
        end if end == range.start => {
            let name = line.slice(start..).chars().take_while(|c| is_word(*c));
            start + name.map(char::len_utf8).sum::<usize>()
        }
        end if end.line == range.start.line => byte(end.character),
        _ => line.len(),
    };
    crate::find::shown(&line.to_string(), start..end)
}

fn range_from_utf16(text: &Rope, range: lsp_types::Range) -> lsp_types::Range {
    lsp_types::Range { start: from_utf16(text, range.start), end: from_utf16(text, range.end) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_what_was_typed() {
        let rank = |typed, name| matched(typed, name).map(|(rank, _)| rank);
        assert_eq!(rank("Write", "Write"), Some(0));
        assert_eq!(rank("Wri", "WriteLine"), Some(1));
        assert_eq!(rank("wri", "WriteLine"), Some(2));
        assert_eq!(rank("wl", "WriteLine"), Some(3));
        assert_eq!(rank("wrli", "WriteLine"), Some(3));
        assert_eq!(rank("line", "WriteLine"), Some(3));
        assert_eq!(rank("rite", "WriteLine"), Some(4));
        assert_eq!(rank("wx", "WriteLine"), None);
        assert_eq!(matched("wl", "WriteLine").unwrap().1, [0..1, 5..6]);
    }

    #[test]
    fn a_brace_has_nothing_to_tell() {
        assert!(says_nothing("") && says_nothing("```csharp\n  \n```"));
        assert!(!says_nothing("```csharp\nclass Cart\n```") && !says_nothing("A cart."));
    }

    #[test]
    fn finds_parameters_in_a_label() {
        let marked = |label: &str, names: &[&str]| {
            let parameters: Vec<_> = names.iter().map(|name| json!({ "label": name })).collect();
            let signature = json!({ "label": label, "parameters": parameters });
            let signature = Signature::read(serde_json::from_value(signature).unwrap());
            // One more than there are: only `params` takes it.
            let found = (0..=names.len()).filter_map(|index| signature.parameter(index));
            found.map(|p| p.range.start).collect::<Vec<_>>()
        };
        assert_eq!(marked("a a.a(a a, int b = 1)", &["a", "b"]), [8, 15]);
        assert_eq!(marked("void F(int a, params int[] b)", &["a", "b"]), [11, 27, 27]);
        assert_eq!(marked("C<K, V> where K : V", &["K", "V"]), [2, 5]);
        assert_eq!(marked("int this[int index]", &["index"]), [13]);
    }

    #[test]
    fn columns_convert_past_an_emoji() {
        // The emoji is one character, two UTF-16 units and four bytes.
        let text = Rope::from_str("a\n😀b");
        assert_eq!(to_utf16(&text, 6), Position::new(1, 2));
        assert_eq!(from_utf16(&text, Position::new(1, 2)), Position::new(1, 1));
        assert_eq!(from_utf16(&text, Position::new(1, 99)), Position::new(1, 2));
    }

    fn edit(line: u32, from: u32, to: u32, new: &str) -> TextEdit {
        TextEdit::new(lsp_types::Range::new(Position::new(line, from), Position::new(line, to)), new.into())
    }

    #[test]
    fn edits_apply_in_any_order() {
        let text = "var 😀 = old;\nold.old();\n";
        let rope = Rope::from_str(text);
        // As the server may send them: unsorted, and twice for a shared file.
        let edits = [edit(1, 4, 7, "newer"), edit(0, 9, 12, "newer"), edit(1, 0, 3, "newer"), edit(0, 9, 12, "newer")];
        let found = changes(&rope, &edits).unwrap();
        let after = "var 😀 = newer;\nnewer.newer();\n";
        assert_eq!(apply(text, &found), after);
        // The cursor stays in front of the same letter.
        for mark in ["var", "= ", ";\n", "();"] {
            assert_eq!(moved(&found, text.find(mark).unwrap()), after.find(mark).unwrap(), "{mark}");
        }
        assert_eq!(moved(&found, text.find("ld;").unwrap()), after.find("ewer;").unwrap());
    }

    #[test]
    fn an_insertion_sent_twice_counts_once() {
        // The server sends only what differs: `Color` to `Colors` adds an s.
        let text = "Color a;";
        let found = changes(&Rope::from_str(text), &[edit(0, 5, 5, "s"), edit(0, 5, 5, "s")]).unwrap();
        assert_eq!(apply(text, &found), "Colors a;");
    }

    #[test]
    fn edits_that_do_not_fit_are_refused() {
        let text = Rope::from_str("one\ntwo");
        assert!(changes(&text, &[edit(2, 0, 1, "x")]).is_err());
        assert!(changes(&text, &[edit(0, 0, 2, "x"), edit(0, 1, 3, "y")]).is_err());
        assert!(changes(&Rope::from_str("a\rb\n"), &[edit(0, 0, 1, "x")]).is_err());
        assert!(changes(&Rope::from_str("a\r\nb"), &[edit(1, 0, 1, "x")]).is_ok());
    }

    #[test]
    fn names_and_lines_around_a_place() {
        let text = Rope::from_str("a\n\t😀 Greet(x);  \n");
        let at = text.to_string().find("eet").unwrap();
        assert_eq!(name_at(&text, at), "Greet");
        assert_eq!(name_at(&text, at + 3), "Greet");
        assert_eq!(name_at(&text, 2), "");
        let (line, hit) = line_of(&text, edit(1, 4, 9, "").range);
        assert_eq!((line.as_str(), &line[hit]), ("😀 Greet(x);", "Greet"));
    }
}
