//! The text system of Linux, and the shaders that blend its glyphs.

use std::borrow::Cow;

use gpui::{FontRun, PlatformTextSystem, RenderGlyphParams, SUBPIXEL_VARIANTS_X, font, point, px};
use gpui_renderer_wgpu::CosmicTextSystem;

#[path = "text/compare.rs"]
mod compare;

fn text_system() -> CosmicTextSystem {
    let system = CosmicTextSystem::new_without_system_fonts("Inter");
    let fonts: [&[u8]; 2] = [
        include_bytes!("../assets/fonts/inter/Inter-Regular.otf"),
        include_bytes!("../assets/fonts/jetbrains-mono/JetBrainsMono-Regular.ttf"),
    ];
    system
        .add_fonts(fonts.map(Cow::Borrowed).into())
        .expect("the bundled fonts");
    system
}

#[test]
fn text_matches_rider() {
    compare::assert_matches_rider(&CosmicTextSystem::new_without_system_fonts("Inter"));
}

#[test]
fn code_columns_are_eight_pixels_wide() {
    let system = text_system();
    let font_id = system.font_id(&font("JetBrains Mono")).expect("the font");
    let text = "\tif (a)\tb";
    let line = system.layout_line(text, px(13.), &[FontRun { len: text.len(), font_id }]);
    let columns: Vec<f32> = line
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.position.x.as_f32() / 8.))
        .collect();
    assert_eq!(columns, [0., 4., 5., 6., 7., 8., 9., 10., 12.]);
    assert_eq!(line.width, px(13. * 8.));
}

#[test]
fn glyphs_between_pixels_go_to_the_nearest_one() {
    let system = text_system();
    let font_id = system.font_id(&font("Inter")).expect("the font");
    let bounds = |variant, scale_factor| {
        let params = RenderGlyphParams {
            font_id,
            glyph_id: system.glyph_for_char(font_id, 'l').expect("a glyph"),
            font_size: px(13.),
            subpixel_variant: point(variant, 0),
            scale_factor,
            is_emoji: false,
            subpixel_rendering: true,
            dilation: Default::default(),
        };
        system.glyph_raster_bounds(&params).expect("bounds").origin.x.0
    };
    let whole = bounds(0, 1.);
    let moved: Vec<i32> = (0..SUBPIXEL_VARIANTS_X).map(|variant| bounds(variant, 1.) - whole).collect();
    assert_eq!(moved, [0, 0, 1, 1]);
}

#[test]
fn shaders_are_valid() {
    let common = include_str!("../vendor/gpui_renderer_wgpu/src/shaders.wgsl");
    let storage = include_str!("../vendor/gpui_renderer_wgpu/src/shaders_storage.wgsl");
    let subpixel = include_str!("../vendor/gpui_renderer_wgpu/src/shaders_subpixel.wgsl");
    let dual_source = "enable dual_source_blending;\n";
    for source in [
        [common, storage].concat(),
        [dual_source, common, storage, subpixel].concat(),
    ] {
        let module = naga::front::wgsl::parse_str(&source).expect("a shader that parses");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::DUAL_SOURCE_BLENDING,
        )
        .validate(&module)
        .expect("a valid shader");
    }
}
