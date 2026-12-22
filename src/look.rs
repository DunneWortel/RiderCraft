//! Rider's dark colors, as measured from its window, set over gpui-kit's theme.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

/// Behind and between the panels, and the lines on them.
pub const FRAME: u32 = 0x26282c;
/// Around tabs that are on, and popups.
pub const EDGE: u32 = 0x3f4248;
/// The open file's tab, and its edge.
pub const TAB: u32 = 0x233558;
pub const TAB_EDGE: u32 = 0x2e4d89;
/// Icons, and the text of the status bar.
pub const ICON: u32 = 0xafb2b7;
pub const STATUS: u32 = 0x9d9fa1;
/// Where the title bar's tint is strongest.
pub const TINT: u32 = 0x59355a;
const PANEL: u32 = 0x191a1c;
const CURRENT_LINE: u32 = 0x202424;
const SELECTED: u32 = 0x33353b;
const PRESSED: u32 = 0x494b4e;
const TEXT: u32 = 0xd1d3d9;
const QUIET: u32 = 0x73767c;
const ACCENT: u32 = 0x3c5d9f;

/// Colors of code, by the highlighter's names.
const CODE: [(&str, u32); 23] = [
    ("attribute", 0xc191ff),
    ("boolean", 0x6c95eb),
    ("comment", 0x85c46c),
    ("comment.doc", 0x85c46c),
    ("constant", 0x66c3cc),
    ("constructor", 0xc191ff),
    ("embedded", 0xbdbdbd),
    ("enum", 0xc191ff),
    ("function", 0x39cc9b),
    ("keyword", 0x6c95eb),
    ("number", 0xed94c0),
    ("operator", 0xbdbdbd),
    ("preproc", 0x6c95eb),
    ("property", 0x66c3cc),
    ("punctuation", 0xbdbdbd),
    ("punctuation.bracket", 0xbdbdbd),
    ("punctuation.delimiter", 0xbdbdbd),
    ("string", 0xc9a26d),
    ("string.escape", 0xd688d4),
    ("string.special", 0xc9a26d),
    ("type", 0xc191ff),
    ("variable", 0xbdbdbd),
    ("variable.special", 0x6c95eb),
];

pub fn apply(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        let hsla = |hex: u32| -> Hsla { rgb(hex).into() };
        theme.mono_font_size = px(14.);
        let code = &mut std::sync::Arc::make_mut(&mut theme.highlight_theme).style;
        code.editor_background = Some(hsla(PANEL));
        code.editor_foreground = Some(hsla(0xbdbdbd));
        code.editor_active_line = Some(hsla(CURRENT_LINE));
        code.editor_line_number = Some(hsla(QUIET));
        code.editor_active_line_number = Some(hsla(0x808080));
        let syntax = CODE.map(|(name, color)| {
            let color = serde_json::to_value(hsla(color)).expect("a color");
            (name.to_string(), serde_json::json!({ "color": color }))
        });
        let syntax = serde_json::Map::from_iter(syntax);
        code.syntax = serde_json::from_value(syntax.into()).expect("colors");
        // Squiggles, and their popup's text. Its frame is like any popup's.
        // The severities' fields are private, but come from theme files.
        let mut status = serde_json::Map::new();
        for (severity, color) in [("error", 0xe8747c), ("warning", 0xdbb05a), ("info", 0x74abd8), ("hint", 0x949eab)] {
            for (part, color) in [("", color), (".background", FRAME), (".border", EDGE)] {
                let color = serde_json::to_value(hsla(color)).expect("a color");
                status.insert(format!("{severity}{part}"), color);
            }
        }
        code.status = serde_json::from_value(status.into()).expect("colors");
        let colors = &mut theme.colors;
        for color in [&mut colors.title_bar, &mut colors.status_bar] {
            *color = hsla(FRAME);
        }
        for color in [&mut colors.title_bar_border, &mut colors.status_bar_border] {
            *color = hsla(FRAME);
        }
        for color in [
            &mut colors.background,
            &mut colors.sidebar,
            &mut colors.list,
            &mut colors.tab_bar,
            &mut colors.tab,
        ] {
            *color = hsla(PANEL);
        }
        colors.popover = hsla(FRAME);
        colors.popover_foreground = hsla(TEXT);
        colors.tab_active = hsla(TAB);
        colors.border = hsla(FRAME);
        colors.foreground = hsla(TEXT);
        colors.tab_active_foreground = hsla(TEXT);
        colors.muted_foreground = hsla(QUIET);
        colors.tab_foreground = hsla(QUIET);
        colors.list_active = hsla(SELECTED);
        colors.list_active_border = hsla(ACCENT);
        colors.ring = hsla(ACCENT);
        colors.list_hover = hsla(FRAME);
        colors.success = hsla(0x57955c);
        // The one button that does what its dialog is for.
        for (color, to) in [
            (&mut colors.button_primary, ACCENT),
            (&mut colors.button_primary_hover, 0x476bb3),
            (&mut colors.button_primary_active, 0x3a5995),
            (&mut colors.button_primary_foreground, 0xffffff),
        ] {
            *color = hsla(to);
        }
        // Quiet buttons: their text, and their fill when hovered or on.
        for color in [
            &mut colors.accent_foreground,
            &mut colors.secondary_foreground,
            &mut colors.button_foreground,
            &mut colors.button_secondary_foreground,
        ] {
            *color = hsla(TEXT);
        }
        for color in [&mut colors.accent, &mut colors.secondary_hover, &mut colors.button_secondary_hover] {
            *color = hsla(SELECTED);
        }
        for color in [&mut colors.secondary_active, &mut colors.button_secondary_active] {
            *color = hsla(PRESSED);
        }
    });
}
