//! RiderCraft's own colors, set over gpui-kit's dark theme.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

/// Behind and between the panels.
pub const FRAME: u32 = 0x24282d;
const PANEL: u32 = 0x181b1f;
const LINE: u32 = 0x2d3238;
const TEXT: u32 = 0xc8ced6;
const QUIET: u32 = 0x858e9a;
const ACCENT: u32 = 0x2a9d8f;

pub fn apply(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        let hsla = |hex: u32| -> Hsla { rgb(hex).into() };
        theme.mono_font_size = px(14.);
        let code = &mut std::sync::Arc::make_mut(&mut theme.highlight_theme).style;
        code.editor_background = Some(hsla(PANEL));
        code.editor_active_line = Some(hsla(0x20242a));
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
        colors.tab_active = hsla(LINE);
        colors.border = hsla(LINE);
        colors.foreground = hsla(TEXT);
        colors.tab_active_foreground = hsla(TEXT);
        colors.muted_foreground = hsla(QUIET);
        colors.tab_foreground = hsla(QUIET);
        colors.list_active = hsla(ACCENT).opacity(0.22);
        colors.list_active_border = hsla(ACCENT);
        colors.list_hover = hsla(LINE);
        colors.success = hsla(0x4fb286);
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
            *color = hsla(0x343a42);
        }
        for color in [&mut colors.secondary_active, &mut colors.button_secondary_active] {
            *color = hsla(0x3f4650);
        }
    });
}
