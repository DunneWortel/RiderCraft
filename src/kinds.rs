//! The icons for what a name in the code stands for.

use std::collections::HashSet;

use gpui_kit::component::input::CompletionIcon;
use gpui_kit::prelude::*;
use lsp_types::CompletionItemKind;
use serde_json::{Value, json};

use crate::{
    icons::{self, Glyph},
    inspections,
};

/// The kinds that the C# server has besides those of LSP.
const OWN: std::ops::RangeInclusive<u64> = 118115..=118122;
/// Our own: the server says that a parameter is a variable.
const PARAMETER: u64 = 1000;

/// Has the completion menu show icons.
pub fn start(cx: &mut gpui_kit::App) {
    cx.set_global(CompletionIcon(|item, _| Some(offered(item.kind).into_any_element())));
}

/// The kinds we can draw, for the server.
pub fn known() -> Vec<u64> {
    (1..=25).chain(OWN).collect()
}

/// The icon for something in the completion menu.
pub fn offered(kind: Option<CompletionItemKind>) -> Glyph {
    match json!(kind).as_u64().unwrap_or_default() {
        2..=4 | 24 | 118122 => icons::METHOD,
        5 => icons::FIELD,
        6 => icons::LOCAL,
        7 | 118118 | 118121 => icons::TYPE,
        8 => icons::INTERFACE,
        9 | 118116 => icons::NAMESPACE,
        10 => icons::PROPERTY,
        13 => icons::ENUM,
        14 => icons::KEYWORD,
        15 | 118117 => icons::SNIPPET,
        17 => icons::UNKNOWN,
        19 => icons::FOLDER,
        20 => icons::ENUM_MEMBER,
        21 => icons::CONSTANT,
        22 | 118119 => icons::STRUCT,
        23 => icons::EVENT,
        25 => icons::TYPE_PARAMETER,
        118120 => icons::DELEGATE,
        PARAMETER => icons::PARAMETER,
        _ => icons::VALUE,
    }
}

/// The icon for one of LSP's `SymbolKind`s, by its number.
pub fn symbol(number: &Value) -> Glyph {
    match number.as_u64().unwrap_or_default() {
        2..=4 => icons::NAMESPACE,
        5 => icons::TYPE,
        6 | 9 | 12 | 25 => icons::METHOD,
        7 => icons::PROPERTY,
        8 => icons::FIELD,
        10 => icons::ENUM,
        11 => icons::INTERFACE,
        13 => icons::LOCAL,
        14 => icons::CONSTANT,
        22 => icons::ENUM_MEMBER,
        23 => icons::STRUCT,
        24 => icons::EVENT,
        26 => icons::TYPE_PARAMETER,
        _ => icons::VALUE,
    }
}

/// Whether `icon`, from `symbol`, is one of a type.
pub fn is_type(icon: Glyph) -> bool {
    [icons::TYPE, icons::STRUCT, icons::INTERFACE, icons::ENUM, icons::DELEGATE].contains(&icon)
}

/// Reads the kind of something that a server offers.
pub fn read(item: &Value) -> Option<CompletionItemKind> {
    serde_json::from_value(item["kind"].clone()).ok()
}

pub fn parameter() -> Option<CompletionItemKind> {
    serde_json::from_value(json!(PARAMETER)).ok()
}

/// The names of the parameters that can be used at `offset`.
pub fn parameters(code: &str, offset: usize) -> HashSet<String> {
    let mut found = HashSet::new();
    inspections::walk(code, |node| {
        if !matches!(node.kind(), "parameter" | "implicit_parameter") {
            return;
        }
        let name = node.child_by_field_name("name").unwrap_or(node);
        let mut holder = node.parent();
        while let Some(list) = holder.filter(|holder| holder.kind().ends_with("parameter_list")) {
            holder = list.parent();
        }
        if holder.is_some_and(|holder| (holder.start_byte()..=holder.end_byte()).contains(&offset)) {
            found.insert(code[name.byte_range()].to_string());
        }
    });
    found
}

#[cfg(test)]
mod tests {
    use super::parameters;

    #[test]
    fn parameters_of_what_is_around() {
        let code = "class A(int one) { void M(string two) { Each(three => { }); Each((four, int five) => 1); } void N(int six) { } }";
        let at = |place: &str| {
            let mut found: Vec<_> = parameters(code, code.find(place).unwrap()).into_iter().collect();
            found.sort();
            found.join(" ")
        };
        assert_eq!(at("Each"), "one two");
        assert_eq!(at("});"), "one three two");
        assert_eq!(at("1);"), "five four one two");
    }
}
