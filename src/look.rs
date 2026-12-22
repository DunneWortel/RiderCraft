//! Rider's dark colors, as measured from its window, set over gpui-kit's theme.

use gpui_kit::component::{ActiveTheme, Theme, ThemeMode};
use gpui_kit::*;

/// Behind and between the panels, and the lines on them.
pub const FRAME: u32 = 0x26282c;
/// Around tabs that are on, and popups.
pub const EDGE: u32 = 0x3f4248;
/// What is chosen in a row of plain tabs, or among boxes.
pub const CHOSEN: u32 = 0x3574f0;
/// The open file's tab, and its edge.
pub const TAB: u32 = 0x233558;
pub const TAB_EDGE: u32 = 0x2e4d89;
/// Icons, and the text of the status bar.
pub const ICON: u32 = 0xafb2b7;
pub const STATUS: u32 = 0x9d9fa1;
/// Where the title bar's tint is strongest.
pub const TINT: u32 = 0x59355a;
/// Breakpoints and their lines, and the lines where the program stands: in the
/// innermost call, and in its callers.
pub const STOP: u32 = 0xdb5c5c;
pub const STOP_LINE: u32 = 0x4a2421;
pub const AT: u32 = 0xf2c55c;
pub const AT_LINE: u32 = 0x6b4c1b;
pub const CALLER_LINE: u32 = 0x2b3a4f;
/// Values shown behind the code, and on the line where the program stands.
pub const BESIDE: u32 = 0x7f848e;
pub const BESIDE_AT: u32 = 0xc9b88f;
/// Values: their names, and text and numbers as in code.
pub const NAME: u32 = 0xe0956a;
pub const STRING: u32 = 0xc9a26d;
pub const NUMBER: u32 = 0xed94c0;
/// Methods that are not the user's own.
pub const OUTSIDE: u32 = 0x9876aa;
pub const RUNS: u32 = 0x57965c;
const PANEL: u32 = 0x191a1c;
/// 0x202424 on a panel, and lets the colors of other lines through.
const CURRENT_LINE: u32 = 0x90c4a40f;
const SELECTED: u32 = 0x33353b;
const PRESSED: u32 = 0x494b4e;
const TEXT: u32 = 0xd1d3d9;
const QUIET: u32 = 0x73767c;
const ACCENT: u32 = 0x3c5d9f;

/// Rider's code is 13 px with whole-pixel columns 8 wide; this size gives those.
const CODE_SIZE: f32 = 40. / 3.;
pub const CODE_LINE: f32 = 22.;
/// Small text, which nearly everything is, comes out at 13 px.
const TEXT_SIZE: f32 = 13. / 0.875;

/// The fonts Rider ships, both under the SIL Open Font License.
macro_rules! fonts {
    ($($file:literal),* $(,)?) => {
        [$(include_bytes!(concat!("../assets/fonts/", $file)) as &[u8]),*]
    };
}
const FONTS: [&[u8]; 6] = fonts![
    "inter/Inter-Regular.ttf",
    "inter/Inter-Medium.ttf",
    "inter/Inter-SemiBold.ttf",
    "inter/Inter-Bold.ttf",
    "jetbrains-mono/JetBrainsMono-Regular.ttf",
    "jetbrains-mono/JetBrainsMono-Bold.ttf",
];

pub const BREAKPOINT: &str = "ridercraft/breakpoint.svg";
pub const BREAKPOINT_CONDITION: &str = "ridercraft/breakpoint-condition.svg";
pub const BREAKPOINT_UNBOUND: &str = "ridercraft/breakpoint-unbound.svg";

/// gpui-kit's icons, and a few of our own.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        let own: &[u8] = match path {
            BREAKPOINT => include_bytes!("../assets/icons/breakpoint.svg"),
            BREAKPOINT_CONDITION => include_bytes!("../assets/icons/breakpoint-condition.svg"),
            BREAKPOINT_UNBOUND => include_bytes!("../assets/icons/breakpoint-unbound.svg"),
            _ => return gpui_kit::assets::AllAssets.load(path),
        };
        Ok(Some(own.into()))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::AllAssets.list(path)
    }
}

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

/// Sets text in the code font, outside an editor.
pub fn code<E: Styled>(element: E, cx: &App) -> E {
    let theme = cx.theme();
    element
        .font_family(theme.mono_font_family.clone())
        .text_size(theme.mono_font_size)
        .font_features(FontFeatures::disable_ligatures())
}

pub fn apply(cx: &mut App) {
    if let Err(error) = cx.text_system().add_fonts(FONTS.map(std::borrow::Cow::Borrowed).into()) {
        log::error!("fonts: {error:#}");
    }
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        let hsla = |hex: u32| -> Hsla { rgb(hex).into() };
        theme.font_family = "Inter".into();
        theme.font_size = px(TEXT_SIZE);
        theme.mono_font_family = "JetBrains Mono".into();
        theme.mono_font_size = px(CODE_SIZE);
        let code = &mut std::sync::Arc::make_mut(&mut theme.highlight_theme).style;
        code.editor_background = Some(hsla(PANEL));
        code.editor_foreground = Some(hsla(0xbdbdbd));
        code.editor_active_line = Some(rgba(CURRENT_LINE).into());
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
