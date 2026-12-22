//! Compares words as a text system draws them with pictures of Rider.
//!
//! The Windows text system's own tests include this file too.

use std::borrow::Cow;

use gpui::{Font, FontRun, FontWeight, PlatformTextSystem, Point, RenderGlyphParams, font, px};

const PANEL: [f32; 3] = [0x19 as f32, 0x1a as f32, 0x1c as f32];

/// What `text_coverage3` in shaders.wgsl does, then the GPU's blending.
fn blend(coverage: f32, color: f32, background: f32) -> f32 {
    const GAMMA: f32 = 1.17;
    let (color, assumed) = (color / 255., 0.1_f32);
    let mixed = (1. - coverage) * assumed.powf(GAMMA) + coverage * color.powf(GAMMA);
    let alpha = (mixed.powf(1. / GAMMA) - assumed) / (color - assumed);
    background + (color * 255. - background) * alpha
}

/// The root mean square difference from the picture, in steps of 255, with the
/// line's origin at `(x, baseline)` in it.
fn difference(
    system: &dyn PlatformTextSystem,
    font: Font,
    text: &str,
    color: u32,
    picture: &[u8],
    (x, baseline): (i32, i32),
) -> f32 {
    // A PPM file: "P6", the width and height, 255, then the pixels.
    let mut lines = picture.splitn(4, |byte| *byte == b'\n').skip(1);
    let size = std::str::from_utf8(lines.next().expect("a size")).expect("text");
    let (width, height) = size.split_once(' ').expect("a width and a height");
    let (width, height): (i32, i32) = (width.parse().unwrap(), height.parse().unwrap());
    let picture = lines.nth(1).expect("pixels");
    let font_id = system.font_id(&font).expect("a bundled font");
    let run = FontRun {
        len: text.len(),
        font_id,
    };
    let line = system.layout_line(text, px(13.), &[run]);
    let mut drawn: Vec<[f32; 3]> = vec![PANEL; (width * height) as usize];
    for glyph in line.runs.iter().flat_map(|run| run.glyphs.iter()) {
        let params = RenderGlyphParams {
            font_id,
            glyph_id: glyph.id,
            font_size: px(13.),
            subpixel_variant: Point::default(),
            scale_factor: 1.,
            is_emoji: false,
            subpixel_rendering: true,
            dilation: Default::default(),
        };
        let bounds = system.glyph_raster_bounds(&params).expect("bounds");
        let (size, pixels) = system.rasterize_glyph(&params, bounds).expect("pixels");
        for (ix, coverage) in pixels.chunks_exact(4).enumerate() {
            let left = x + glyph.position.x.as_f32() as i32 + bounds.origin.x.0;
            let column = left + ix as i32 % size.width.0;
            let row = baseline + bounds.origin.y.0 + ix as i32 / size.width.0;
            let at = (row * width + column) as usize;
            for channel in 0..3 {
                let color = (color >> (16 - 8 * channel) & 0xff) as f32;
                let coverage = f32::from(coverage[2 - channel]) / 255.;
                drawn[at][channel] = blend(coverage, color, drawn[at][channel]);
            }
        }
    }
    let squares: f32 = picture
        .iter()
        .zip(drawn.iter().flatten())
        .map(|(rider, drawn)| (f32::from(*rider) - drawn).powi(2))
        .sum();
    (squares / (drawn.len() * 3) as f32).sqrt()
}

pub fn assert_matches_rider(system: &dyn PlatformTextSystem) {
    let fonts: [&[u8]; 3] = [
        include_bytes!("../../assets/fonts/inter/Inter-Regular.otf"),
        include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-Regular.ttf"),
        include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-Bold.ttf"),
    ];
    system
        .add_fonts(fonts.map(Cow::Borrowed).into())
        .expect("the bundled fonts");
    let bold = |family: &'static str, weight| Font {
        weight,
        ..font(family)
    };
    let code = font("JetBrains Mono");
    let bold_code = bold("JetBrains Mono", FontWeight::BOLD);
    let heading = bold("Inter", FontWeight::SEMIBOLD);
    let pictures: [(_, _, _, &[u8], _); 4] = [
        (code, "while", 0x6c95eb, include_bytes!("while.ppm"), (3, 12)),
        (bold_code, "AttachedToParent", 0x66c3cc, include_bytes!("attached.ppm"), (0, 13)),
        (heading, "Debug", 0xd1d3d9, include_bytes!("debug.ppm"), (3, 13)),
        // After the heading, which must not make its font bold everywhere.
        (font("Inter"), "Dependencies", 0xd1d3d9, include_bytes!("dependencies.ppm"), (3, 12)),
    ];
    let differences = pictures.map(|(font, text, color, picture, origin)| {
        (text, difference(system, font, text, color, picture, origin))
    });
    assert!(differences.iter().all(|(_, difference)| *difference < 1.5), "{differences:?}");
}
