//! Rider's colors, set over gpui-kit's theme: the dark ones as measured from its window, the light
//! ones as its themes have them.

use std::cell::Cell;

use gpui_kit::base::{ScrollbarStyles, ScrollbarThumbStyle};
use gpui_kit::component::highlighter::{LanguageConfig, LanguageRegistry};
use gpui_kit::component::{ActiveTheme, Theme, ThemeMode, scroll::ScrollbarMode};
use gpui_kit::*;

use crate::settings::{Look, Settings};

thread_local! {
    /// Everything is drawn from one thread.
    static LIGHT: Cell<bool> = const { Cell::new(false) };
}

pub fn is_light() -> bool {
    LIGHT.get()
}

/// A color in the dark theme and in the light one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shade(pub u32, pub u32);

impl Shade {
    fn now(self) -> u32 {
        if is_light() { self.1 } else { self.0 }
    }

    pub fn rgb(self) -> Rgba {
        rgb(self.now())
    }

    /// Of a color with its opacity as the last byte.
    pub fn rgba(self) -> Rgba {
        rgba(self.now())
    }
}

/// Behind and between the panels, and the lines on them.
pub const FRAME: Shade = Shade(0x26282c, 0xe9eaee);
/// Behind popups.
pub const POPUP: Shade = Shade(0x26282c, 0xffffff);
/// Around tabs that are on, and popups.
pub const EDGE: Shade = Shade(0x3f4248, 0xd1d3d9);
/// What is chosen in a row of plain tabs, or among boxes.
pub const CHOSEN: Shade = Shade(0x3574f0, 0x3574f0);
/// What is drawn on it.
pub const ON: Shade = Shade(0xc3c5cb, 0xffffff);
/// The open file's tab, and its edge.
pub const TAB: Shade = Shade(0x233558, 0xe3ebfe);
pub const TAB_EDGE: Shade = Shade(0x2e4d89, 0xa7c5ff);
/// The text of the status bar.
pub const STATUS: Shade = Shade(0x9d9fa1, 0x5f6269);
/// Thin lines between buttons.
pub const LINE: Shade = Shade(0x434547, 0xccced3);
/// Filled buttons: to start again, and to stop. The dot of what is running.
pub const GO: Shade = Shade(0x338555, 0x338555);
pub const HALT: Shade = Shade(0xc54e58, 0xc54e58);
pub const LIVE: Shade = Shade(0x5fb865, 0x4e9d6c);
/// Breakpoints and their lines, and the lines where the program stands: in the
/// innermost call, and in its callers.
pub const STOP: Shade = Shade(0xdb5c5c, 0xdb3b4b);
pub const STOP_LINE: Shade = Shade(0x4a2421, 0xfae6e6);
/// Behind the name at the cursor wherever it is used, and where it gets a value.
pub const SAME: Shade = Shade(0x373b39, 0xedebfc);
pub const SAME_WRITTEN: Shade = Shade(0x402f33, 0xfce8f4);
pub const AT: Shade = Shade(0xf2c55c, 0xffaf0f);
/// The number on a bookmark.
pub const ON_MARK: Shade = Shade(0x191a1c, 0x000000);
pub const AT_LINE: Shade = Shade(0x6b4c1b, 0xffe8a8);
pub const CALLER_LINE: Shade = Shade(0x2b3a4f, 0xd4e2ff);
/// What stands beside code: boxes with the names of parameters and with types,
/// how often members are used, and lines that show the blocks.
pub const CHIP: Shade = Shade(0x2b2c2d, 0xebecf0);
pub const ASIDE: Shade = Shade(0x84888f, 0x73767c);
pub const ASIDE_ICON: Shade = Shade(0x6f757b, 0x9fa2a8);
pub const CHIP_TEXT: Shade = Shade(0x75787d, 0x7a7e85);
/// The part of a scrollbar that moves.
/// Lets what is below it through.
const THUMB: Shade = Shade(0x58576172, 0x73767c50);
const THUMB_HELD: Shade = Shade(0x8a8b9472, 0x5f626980);
pub const CARET_MARK: Shade = Shade(0x2e436e, 0xa7c5ff);
/// The number of the line with the cursor.
pub const ACTIVE_NUMBER: Shade = Shade(0x808080, 0x767a8a);
pub const GUIDE: Shade = Shade(0x404040, 0xebecf0);
/// Problems next to the scrollbar.
pub const ERROR: Shade = Shade(0xdb5c5c, 0xdb3b4b);
/// Text that does something when it is clicked.
pub const LINK: Shade = Shade(0x6b9bfa, 0x2f5eb9);
/// Names of files, by what was done to them since the last commit.
pub const MODIFIED: Shade = Shade(0x6897bb, 0x0033b3);
pub const ADDED: Shade = Shade(0x629755, 0x067d17);
pub const DELETED: Shade = Shade(0x6c6c6c, 0x6c707e);
pub const CONFLICT: Shade = Shade(0xd1675a, 0xde1b2e);
pub const UNVERSIONED: Shade = Shade(0xd1675a, 0xb23247);
/// Marks beside the code, for the same.
pub const MARK_MODIFIED: Shade = Shade(0x293a5f, 0x88adf7);
pub const MARK_ADDED: Shade = Shade(0x2c4722, 0x7fc784);
pub const MARK_DELETED: Shade = Shade(0xbf3428, 0x767a8a);
/// Beside lines whose code ran, ran in part, or did not run.
pub const COVERED: Shade = Shade(0x4a8a52, 0x62b543);
pub const PARTLY_COVERED: Shade = Shade(0xc29a3a, 0xf0b81f);
pub const UNCOVERED: Shade = Shade(0xb3474b, 0xe8686b);
/// How much of the time a method took.
pub const HEAT: Shade = Shade(0xc77d55, 0xe08855);
pub const WARNING: Shade = Shade(0xd9b72b, 0xe0a100);
pub const SUGGESTION: Shade = Shade(0x4e9d6c, 0x55a76a);
/// On breakpoints that the debugger found code for.
pub const CHECK: Shade = Shade(0xdfe1e5, 0xffffff);
/// Values shown behind the code.
pub const BESIDE: Shade = Shade(0x787878, 0x8c8c8c);
/// Names that nothing uses.
pub const UNUSED: Shade = Shade(0x787878, 0x8c8c8c);
/// Around a field that is typed in.
pub const FOCUS: Shade = Shade(0x3871e1, 0x3871e1);
/// Values: their names, and text and numbers as in code.
pub const NAME: Shade = Shade(0xe0956a, 0x7d3c3c);
pub const STRING: Shade = Shade(0xc9a26d, 0x8c6c41);
pub const NUMBER: Shade = Shade(0xed94c0, 0xab2f6b);
/// The other colours of code, for files that `ink` colours.
pub const KEYWORD: Shade = Shade(0x6c95eb, 0x0f54d6);
pub const MEMBER: Shade = Shade(0x66c3cc, 0x0093a1);
pub const COMMENT: Shade = Shade(0x85c46c, 0x248700);
pub const TYPE: Shade = Shade(0xc191ff, 0x6b2fba);
/// Methods that are not the user's own.
pub const OUTSIDE: Shade = Shade(0x9876aa, 0x6b2fba);
pub const RUNS: Shade = Shade(0x57965c, 0x338555);
pub const PANEL: Shade = Shade(0x191a1c, 0xffffff);
/// 0x202424 on a panel, and lets the colors of other lines through.
pub const CURRENT_LINE: Shade = Shade(0x90c4a40f, 0x3574f00d);
pub const SELECTED: Shade = Shade(0x33353b, 0xdcdee3);
pub const PRESSED: Shade = Shade(0x494b4e, 0xccced3);
const TEXT: Shade = Shade(0xd1d3d9, 0x000000);
const QUIET: Shade = Shade(0x73767c, 0x73767c);
const ACCENT: Shade = Shade(0x3c5d9f, 0x3871e1);

/// The size of code that everything around it is measured for.
pub const CODE_SIZE: f32 = 13.;
/// Small text, which nearly everything is, comes out at 13 px.
const TEXT_SIZE: f32 = 13. / 0.875;

/// The fonts Rider ships, both under the SIL Open Font License.
macro_rules! fonts {
    ($($file:literal),* $(,)?) => {
        [$(include_bytes!(concat!("../assets/fonts/", $file)) as &[u8]),*]
    };
}
const FONTS: [&[u8]; 4] = fonts![
    "inter/Inter-Regular.otf",
    "jetbrains-mono/JetBrainsMono-Regular.ttf",
    "jetbrains-mono/JetBrainsMono-Bold.ttf",
    "jetbrains-mono/JetBrainsMono-Italic.ttf",
];

pub const BREAKPOINT: &str = "ridercraft/breakpoint.svg";
pub const BREAKPOINT_BOUND: &str = "ridercraft/breakpoint-bound.svg";
pub const BREAKPOINT_CHECK: &str = "ridercraft/breakpoint-check.svg";
pub const BREAKPOINT_CONDITION: &str = "ridercraft/breakpoint-condition.svg";
pub const BREAKPOINT_UNBOUND: &str = "ridercraft/breakpoint-unbound.svg";

/// RiderCraft's own icon, at twice the size it has in the title bar.
pub const LOGO: &str = "ridercraft/app-icon.png";

/// gpui-kit's icons, and a few of our own.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        let own: &[u8] = match path {
            BREAKPOINT => include_bytes!("../assets/icons/breakpoint.svg"),
            BREAKPOINT_BOUND => include_bytes!("../assets/icons/breakpoint-bound.svg"),
            BREAKPOINT_CHECK => include_bytes!("../assets/icons/breakpoint-check.svg"),
            BREAKPOINT_CONDITION => include_bytes!("../assets/icons/breakpoint-condition.svg"),
            BREAKPOINT_UNBOUND => include_bytes!("../assets/icons/breakpoint-unbound.svg"),
            LOGO => include_bytes!("../assets/app-icon/ridercraft-40.png"),
            _ => match crate::icons::load(path) {
                Some(icon) => return Ok(Some(icon.into_bytes().into())),
                None => return gpui_kit::assets::AllAssets.load(path),
            },
        };
        Ok(Some(own.into()))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::AllAssets.list(path)
    }
}

/// Text in a terminal, and the sixteen colors that programs choose from.
pub const CONSOLE: Shade = Shade(0xbcbec4, 0x080808);
pub const ANSI: [Shade; 16] = [
    Shade(0x000000, 0x000000),
    Shade(0xf0524f, 0xce0505),
    Shade(0x5c962c, 0x067d17),
    Shade(0xa68a0d, 0xb28c00),
    Shade(0x3993d4, 0x063fdb),
    Shade(0xa771bf, 0xb309b3),
    Shade(0x00a3a3, 0x028e8e),
    Shade(0x808080, 0x929292),
    Shade(0x595959, 0x656565),
    Shade(0xff4050, 0xff1616),
    Shade(0x4fc414, 0x16b42c),
    Shade(0xe5bf00, 0xecc32c),
    Shade(0x1fb0ff, 0x2d61f0),
    Shade(0xed7eed, 0xe617e6),
    Shade(0x00e5e5, 0x15c1c1),
    Shade(0xffffff, 0xc9c9c9),
];

/// Colors of code, by the highlighter's names.
const CODE: [(&str, Shade); 27] = [
    ("attribute", Shade(0xc191ff, 0x6b2fba)),
    ("boolean", Shade(0x6c95eb, 0x0f54d6)),
    ("comment", Shade(0x85c46c, 0x248700)),
    ("comment.doc", Shade(0x85c46c, 0x248700)),
    ("constant", Shade(0x66c3cc, 0x0093a1)),
    ("constructor", Shade(0xc191ff, 0x6b2fba)),
    ("embedded", Shade(0xbdbdbd, 0x383838)),
    ("enum", Shade(0xc191ff, 0x6b2fba)),
    ("function", Shade(0x39cc9b, 0x00855f)),
    ("keyword", Shade(0x6c95eb, 0x0f54d6)),
    ("number", Shade(0xed94c0, 0xab2f6b)),
    ("operator", Shade(0xbdbdbd, 0x383838)),
    ("preproc", Shade(0x6c95eb, 0x0f54d6)),
    ("primary", Shade(0x66c3cc, 0x0093a1)),
    ("property", Shade(0x66c3cc, 0x0093a1)),
    ("punctuation", Shade(0xbdbdbd, 0x383838)),
    ("punctuation.bracket", Shade(0xbdbdbd, 0x383838)),
    ("punctuation.delimiter", Shade(0xbdbdbd, 0x383838)),
    ("string", Shade(0xc9a26d, 0x8c6c41)),
    ("string.escape", Shade(0xd688d4, 0x8f3b8c)),
    ("string.special", Shade(0xc9a26d, 0x8c6c41)),
    ("tag", Shade(0x6c95eb, 0x0f54d6)),
    ("title", Shade(0xc191ff, 0x6b2fba)),
    ("label", Shade(0xbdbdbd, 0x383838)),
    ("type", Shade(0xc191ff, 0x6b2fba)),
    ("variable", Shade(0xbdbdbd, 0x383838)),
    ("variable.special", Shade(0x6c95eb, 0x0f54d6)),
];

/// Sets text in the code font, outside an editor.
pub fn code<E: Styled>(element: E, cx: &App) -> E {
    let theme = cx.theme();
    element
        .font_family(theme.mono_font_family.clone())
        .text_size(theme.mono_font_size)
        .font_features(features(cx))
}

/// How high a line of code is.
pub fn code_line(cx: &App) -> f32 {
    let settings = Settings::of(cx);
    (settings.code_size * settings.line_height).round()
}

pub fn features(cx: &App) -> FontFeatures {
    if Settings::of(cx).ligatures { FontFeatures::default() } else { FontFeatures::disable_ligatures() }
}

/// Takes over the size that the user chose for code.
pub fn resize(cx: &mut App) {
    let (size, font) = (px(Settings::of(cx).code_size), code_font(cx));
    Theme::update(cx, |theme| {
        theme.mono_font_size = size;
        theme.mono_font_family = font;
    });
}

/// The font that came with the program.
pub const CODE_FONT: &str = "JetBrains Mono";

fn code_font(cx: &App) -> SharedString {
    match Settings::of(cx).code_font.trim() {
        "" => CODE_FONT.into(),
        font => font.to_string().into(),
    }
}

pub fn apply(cx: &mut App) {
    Settings::start(cx);
    if let Err(error) = cx.text_system().add_fonts(FONTS.map(std::borrow::Cow::Borrowed).into()) {
        log::error!("fonts: {error:#}");
    }
    teach();
    crate::kinds::start(cx);
    repaint(cx);
}

/// The colors of F# signature files, whose grammar is a smaller one.
const SIGNATURES: &str = r#"
[(line_comment) (block_comment) (xml_doc)] @comment
[(string) (triple_quoted_string) (verbatim_string) (char)] @string
[(xint) (int) (int16) (uint16) (int32) (uint32) (int64) (uint64) (ieee32) (ieee64) (float) (decimal)] @number
(bool) @boolean
(type_name type_name: (_) @type)
(exception_definition exception_name: (_) @type)
(simple_type) @type
(member_signature . (identifier) @function)
(value_declaration_left . (_) @variable)
(union_type_case (identifier) @constant)
(record_field . (identifier) @property)
(compiler_directive_decl) @preproc
["|" "=" "->" "*"] @operator
["open" "abstract" "delegate" "static" "inline" "mutable" "override" "rec" (access_modifier) "member" "enum" "type"
 "exception" "inherit" "interface" "and" "class" "struct" "as" "begin" "end" "default" "get" "set" "new" "of" "val"
 "module" "namespace" "with" "when" "null"] @keyword
"#;

/// Has the editor color the languages that it doesn't know by itself.
fn teach() {
    let languages = LanguageRegistry::singleton();
    // Its names for what has a color, in place of those that other editors use.
    let named = |query: &str| {
        let names = [
            ("@module", "@type"),
            ("@function.call", "@function"),
            ("@function.member", "@function"),
            ("@variable.member", "@property"),
            ("@variable.parameter", "@variable"),
            ("@keyword.directive", "@preproc"),
            ("@namespace", "@variable"),
            ("@markup.raw", "@string"),
            ("@markup", "@embedded"),
            ("@character", "@string"),
            ("@spell", ""),
        ];
        names.iter().fold(query.to_string(), |query, (from, to)| query.replace(from, to))
    };
    let add = |name: &str, language: tree_sitter::Language, colors: &str| {
        languages.register(name, &LanguageConfig::new(name.to_string(), language, Vec::new(), &named(colors), "", ""));
    };
    add("xml", tree_sitter_xml::LANGUAGE_XML.into(), tree_sitter_xml::XML_HIGHLIGHT_QUERY);
    add("fsharp", tree_sitter_fsharp::LANGUAGE_FSHARP.into(), tree_sitter_fsharp::HIGHLIGHTS_QUERY);
    add("fsharp-signature", tree_sitter_fsharp::LANGUAGE_SIGNATURE.into(), SIGNATURES);
    add("vb", tree_sitter_vbnet::LANGUAGE.into(), tree_sitter_vbnet::HIGHLIGHTS_QUERY);
}

/// Takes over the theme that the user chose, or that the system has.
pub fn repaint(cx: &mut App) {
    let light = match Settings::of(cx).theme {
        Look::Dark => false,
        Look::Light => true,
        Look::System => matches!(cx.window_appearance(), WindowAppearance::Light | WindowAppearance::VibrantLight),
    };
    LIGHT.set(light);
    let (code_size, font) = (px(Settings::of(cx).code_size), code_font(cx));
    Theme::change(if light { ThemeMode::Light } else { ThemeMode::Dark }, None, cx);
    Theme::update(cx, |theme| {
        let hsla = |shade: Shade| -> Hsla { shade.rgb().into() };
        theme.font_family = "Inter".into();
        theme.font_size = px(TEXT_SIZE);
        theme.mono_font_family = font;
        theme.mono_font_size = code_size;
        let code = &mut std::sync::Arc::make_mut(&mut theme.highlight_theme).style;
        code.editor_background = Some(hsla(PANEL));
        code.editor_foreground = Some(hsla(Shade(0xbdbdbd, 0x383838)));
        code.editor_active_line = Some(CURRENT_LINE.rgba().into());
        code.editor_line_number = Some(hsla(QUIET));
        code.editor_active_line_number = Some(hsla(ACTIVE_NUMBER));
        let syntax = CODE.map(|(name, color)| {
            let color = serde_json::to_value(hsla(color)).expect("a color");
            let weight = if name == "primary" { 700 } else { 400 };
            (name.to_string(), serde_json::json!({ "color": color, "font_weight": weight }))
        });
        let syntax = serde_json::Map::from_iter(syntax);
        code.syntax = serde_json::from_value(syntax.into()).expect("colors");
        // Squiggles, and their popup's text. Its frame is like any popup's.
        // The severities' fields are private, but come from theme files.
        let mut status = serde_json::Map::new();
        for (severity, color) in [("error", Shade(0xe8747c, 0xdb3b4b)), ("warning", Shade(0xdbb05a, 0xa56906)), ("info", Shade(0x74abd8, 0x2f5eb9)), ("hint", Shade(0x949eab, 0x5f6269))] {
            for (part, color) in [("", color), (".background", POPUP), (".border", EDGE)] {
                let color = serde_json::to_value(hsla(color)).expect("a color");
                status.insert(format!("{severity}{part}"), color);
            }
        }
        code.status = serde_json::from_value(status.into()).expect("colors");
        theme.scrollbar_mode = ScrollbarMode::Always;
        let colors = &mut theme.colors;
        colors.scrollbar = transparent_black();
        colors.scrollbar_thumb = THUMB.rgba().into();
        colors.scrollbar_thumb_hover = THUMB_HELD.rgba().into();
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
        colors.popover = hsla(POPUP);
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
        colors.success = hsla(Shade(0x57955c, 0x338555));
        // Ticked boxes, and the one button that does what its dialog is for.
        for (color, to) in [
            (&mut colors.primary, Shade(0x3574f0, 0x3574f0)),
            (&mut colors.primary_foreground, Shade(0xffffff, 0xffffff)),
            (&mut colors.button_primary, Shade(0x3871e1, 0x3871e1)),
            (&mut colors.button_primary_hover, Shade(0x467ff2, 0x467ff2)),
            (&mut colors.button_primary_active, Shade(0x2e5fc2, 0x2e5fc2)),
            (&mut colors.button_primary_foreground, Shade(0xffffff, 0xffffff)),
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
    // The part of the theme that has the scrollbars' shape, which the update above made anew.
    let thumb = |color: Shade| move |style: ScrollbarThumbStyle| style.bg(color.rgba()).width(px(9.)).inset(px(2.)).radius(px(4.5));
    let styles = ScrollbarStyles::default()
        .track(|style| style.bg(transparent_black()).width(px(13.)))
        .thumb(thumb(THUMB))
        .thumb_hover(thumb(THUMB_HELD))
        .thumb_active(thumb(THUMB_HELD));
    let theme = cx.global_mut::<gpui_kit::base::Theme>();
    theme.scrollbar = theme.scrollbar.clone().with_styles(styles);
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::highlighter::{HighlightTheme, SyntaxHighlighter};

    /// The pieces of `code` with a color.
    fn colored<'a>(language: &str, code: &'a str) -> Vec<&'a str> {
        super::teach();
        let mut highlighter = SyntaxHighlighter::new(language);
        highlighter.update(None, &ropey::Rope::from_str(code), None);
        let theme = HighlightTheme::default_dark();
        let styles = highlighter.styles(&(0..code.len()), &*theme);
        styles.into_iter().filter(|(_, style)| style.color.is_some()).map(|(range, _)| &code[range]).collect()
    }

    #[test]
    fn colors_other_languages() {
        let all = [
            ("xml", "<!-- c --><Grid Width=\"3\"/>", ["Grid", "Width", "3"]),
            ("fsharp", "// c\nlet add a = \"x\"\n", ["// c", "let", "\"x\""]),
            ("fsharp-signature", "module A\n\nval add: int -> int\n", ["module", "val", "int"]),
            ("cpp", "// c\nclass A { int x = 3; };\n#include \"a.h\"\n", ["// c", "class", "\"a.h\""]),
            ("vb", "' c\nPublic Class A\n    Dim x As String = \"x\"\nEnd Class\n", ["Public", "Class", "\"x\""]),
        ];
        for (language, code, wanted) in all {
            let found = colored(language, code);
            for piece in wanted {
                assert!(found.iter().any(|one| one.contains(piece)), "{language}: {piece} in {found:?}");
            }
        }
    }
}
