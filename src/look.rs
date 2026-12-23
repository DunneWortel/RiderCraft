//! Rider's dark colors, as measured from its window, set over gpui-kit's theme.

use gpui_kit::base::{ScrollbarStyles, ScrollbarThumbStyle};
use gpui_kit::component::{ActiveTheme, Theme, ThemeMode, scroll::ScrollbarMode};
use gpui_kit::*;

use crate::settings::Settings;

/// Behind and between the panels, and the lines on them.
pub const FRAME: u32 = 0x26282c;
/// Around tabs that are on, and popups.
pub const EDGE: u32 = 0x3f4248;
/// What is chosen in a row of plain tabs, or among boxes.
pub const CHOSEN: u32 = 0x3574f0;
/// The open file's tab, and its edge.
pub const TAB: u32 = 0x233558;
pub const TAB_EDGE: u32 = 0x2e4d89;
/// The text of the status bar.
pub const STATUS: u32 = 0x9d9fa1;
/// Thin lines between buttons.
pub const LINE: u32 = 0x434547;
/// Filled buttons: to start again, and to stop. The dot of what is running.
pub const GO: u32 = 0x338555;
pub const HALT: u32 = 0xc54e58;
pub const LIVE: u32 = 0x5fb865;
/// Breakpoints and their lines, and the lines where the program stands: in the
/// innermost call, and in its callers.
pub const STOP: u32 = 0xdb5c5c;
pub const STOP_LINE: u32 = 0x4a2421;
pub const AT: u32 = 0xf2c55c;
pub const AT_LINE: u32 = 0x6b4c1b;
pub const CALLER_LINE: u32 = 0x2b3a4f;
/// What stands beside code: boxes with the names of parameters and with types,
/// how often members are used, and lines that show the blocks.
pub const CHIP: u32 = 0x2b2c2d;
pub const ASIDE: u32 = 0x84888f;
pub const ASIDE_ICON: u32 = 0x6f757b;
pub const CHIP_TEXT: u32 = 0x75787d;
/// The part of a scrollbar that moves.
/// Lets what is below it through.
const THUMB: u32 = 0x58576172;
const THUMB_HELD: u32 = 0x8a8b9472;
pub const CARET_MARK: u32 = 0x2e436e;
/// The number of the line with the cursor.
pub const ACTIVE_NUMBER: u32 = 0x808080;
pub const GUIDE: u32 = 0x404040;
/// Problems next to the scrollbar.
pub const ERROR: u32 = 0xdb5c5c;
/// Text that does something when it is clicked.
pub const LINK: u32 = 0x6b9bfa;
/// Names of files, by what was done to them since the last commit.
pub const MODIFIED: u32 = 0x6897bb;
pub const ADDED: u32 = 0x629755;
pub const DELETED: u32 = 0x6c6c6c;
pub const CONFLICT: u32 = 0xd1675a;
pub const UNVERSIONED: u32 = 0xd1675a;
/// Marks beside the code, for the same.
pub const MARK_MODIFIED: u32 = 0x293a5f;
pub const MARK_ADDED: u32 = 0x2c4722;
pub const MARK_DELETED: u32 = 0xbf3428;
pub const WARNING: u32 = 0xd9b72b;
/// On breakpoints that the debugger found code for.
pub const CHECK: u32 = 0xdfe1e5;
/// Values shown behind the code.
pub const BESIDE: u32 = 0x787878;
/// Names that nothing uses.
pub const UNUSED: u32 = 0x787878;
/// Around a field that is typed in.
pub const FOCUS: u32 = 0x3871e1;
/// Values: their names, and text and numbers as in code.
pub const NAME: u32 = 0xe0956a;
pub const STRING: u32 = 0xc9a26d;
pub const NUMBER: u32 = 0xed94c0;
/// Methods that are not the user's own.
pub const OUTSIDE: u32 = 0x9876aa;
pub const RUNS: u32 = 0x57965c;
pub const PANEL: u32 = 0x191a1c;
/// 0x202424 on a panel, and lets the colors of other lines through.
pub const CURRENT_LINE: u32 = 0x90c4a40f;
pub const SELECTED: u32 = 0x33353b;
pub const PRESSED: u32 = 0x494b4e;
const TEXT: u32 = 0xd1d3d9;
const QUIET: u32 = 0x73767c;
const ACCENT: u32 = 0x3c5d9f;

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
pub const CONSOLE: u32 = 0xbcbec4;
pub const ANSI: [u32; 16] = [
    0x000000, 0xf0524f, 0x5c962c, 0xa68a0d, 0x3993d4, 0xa771bf, 0x00a3a3, 0x808080, //
    0x595959, 0xff4050, 0x4fc414, 0xe5bf00, 0x1fb0ff, 0xed7eed, 0x00e5e5, 0xffffff,
];

/// Colors of code, by the highlighter's names.
const CODE: [(&str, u32); 24] = [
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
    ("primary", 0x66c3cc),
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
    let size = px(Settings::of(cx).code_size);
    Theme::update(cx, |theme| theme.mono_font_size = size);
}

pub fn apply(cx: &mut App) {
    Settings::start(cx);
    let code_size = px(Settings::of(cx).code_size);
    if let Err(error) = cx.text_system().add_fonts(FONTS.map(std::borrow::Cow::Borrowed).into()) {
        log::error!("fonts: {error:#}");
    }
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        let hsla = |hex: u32| -> Hsla { rgb(hex).into() };
        theme.font_family = "Inter".into();
        theme.font_size = px(TEXT_SIZE);
        theme.mono_font_family = "JetBrains Mono".into();
        theme.mono_font_size = code_size;
        let code = &mut std::sync::Arc::make_mut(&mut theme.highlight_theme).style;
        code.editor_background = Some(hsla(PANEL));
        code.editor_foreground = Some(hsla(0xbdbdbd));
        code.editor_active_line = Some(rgba(CURRENT_LINE).into());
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
        for (severity, color) in [("error", 0xe8747c), ("warning", 0xdbb05a), ("info", 0x74abd8), ("hint", 0x949eab)] {
            for (part, color) in [("", color), (".background", FRAME), (".border", EDGE)] {
                let color = serde_json::to_value(hsla(color)).expect("a color");
                status.insert(format!("{severity}{part}"), color);
            }
        }
        code.status = serde_json::from_value(status.into()).expect("colors");
        theme.scrollbar_mode = ScrollbarMode::Always;
        let colors = &mut theme.colors;
        colors.scrollbar = transparent_black();
        colors.scrollbar_thumb = rgba(THUMB).into();
        colors.scrollbar_thumb_hover = rgba(THUMB_HELD).into();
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
        // Ticked boxes, and the one button that does what its dialog is for.
        for (color, to) in [
            (&mut colors.primary, 0x3574f0),
            (&mut colors.primary_foreground, 0xffffff),
            (&mut colors.button_primary, 0x3871e1),
            (&mut colors.button_primary_hover, 0x467ff2),
            (&mut colors.button_primary_active, 0x2e5fc2),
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
    // The part of the theme that has the scrollbars' shape, which the update above made anew.
    let thumb = |color: u32| move |style: ScrollbarThumbStyle| style.bg(rgba(color)).width(px(9.)).inset(px(2.)).radius(px(4.5));
    let styles = ScrollbarStyles::default()
        .track(|style| style.bg(transparent_black()).width(px(13.)))
        .thumb(thumb(THUMB))
        .thumb_hover(thumb(THUMB_HELD))
        .thumb_active(thumb(THUMB_HELD));
    let theme = cx.global_mut::<gpui_kit::base::Theme>();
    theme.scrollbar = theme.scrollbar.clone().with_styles(styles);
}
