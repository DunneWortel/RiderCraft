//! FreeType rasterization for the fonts an application adds, at whole pixels.
//!
//! The Java runtime under the JetBrains IDEs draws this way: outlines hinted by
//! the font's own instructions, whole-pixel advances and origins, and one
//! coverage sample per color channel, a third of a pixel apart, with no filter.

use std::{borrow::Cow, collections::HashMap, ffi::CStr, mem::MaybeUninit};

use freetype_sys::*;
use gpui::{Bounds, DevicePixels, FontId, Pixels, RenderGlyphParams, ShapedRun, point, px, size};

/// A third of a pixel in FreeType's 26.6 fixed point.
const THIRD: FT_Pos = 21;

/// How much thicker a font without a bold face gets, as a part of its size.
const EMBOLDEN: FT_Pos = 32;

/// A font in [`HintedFonts`].
#[derive(Clone, Copy, Debug)]
pub struct HintedFont {
    face: usize,
    embolden: bool,
}

impl HintedFont {
    /// The same font with thicker strokes, for a family without a bold face. It
    /// takes no more room, as in the JetBrains IDEs.
    pub fn emboldened(self) -> Self {
        Self {
            embolden: true,
            ..self
        }
    }
}

pub struct HintedFonts {
    library: FT_Library,
    faces: Vec<Face>,
    /// Advances in whole pixels, by face, size in 1/64 pixels and glyph.
    advances: HashMap<(usize, FT_F26Dot6, u32), Option<f32>>,
}

struct Face {
    face: FT_Face,
    name: String,
    load_flags: FT_Int32,
    // FreeType reads from this until the face is dropped.
    _data: Cow<'static, [u8]>,
}

// FreeType objects may move between threads. Every use takes `&mut self`.
unsafe impl Send for HintedFonts {}
unsafe impl Sync for HintedFonts {}

/// The coverage of a glyph, as the wgpu atlas takes it: BGRA for subpixel
/// rendering, one byte per pixel otherwise.
pub struct HintedGlyph {
    /// Relative to the whole pixel the glyph's origin is in.
    pub bounds: Bounds<DevicePixels>,
    pub pixels: Vec<u8>,
}

impl Default for HintedFonts {
    fn default() -> Self {
        let mut library = std::ptr::null_mut();
        let error = unsafe { FT_Init_FreeType(&mut library) };
        assert_eq!(error, 0, "FreeType does not start");
        Self {
            library,
            faces: Vec::new(),
            advances: HashMap::new(),
        }
    }
}

impl Drop for HintedFonts {
    fn drop(&mut self) {
        // Drops the faces too.
        unsafe { FT_Done_FreeType(self.library) };
    }
}

impl HintedFonts {
    /// Fonts FreeType can't read, and variable fonts, stay with the platform.
    pub fn add(&mut self, data: Cow<'static, [u8]>) {
        let mut face = std::ptr::null_mut();
        let error = unsafe {
            FT_New_Memory_Face(
                self.library,
                data.as_ptr(),
                data.len() as FT_Long,
                0,
                &mut face,
            )
        };
        if error != 0 {
            return;
        }
        let name = unsafe { FT_Get_Postscript_Name(face) };
        // The platform picks an instance of a variable font. FreeType would not know which.
        let is_variable = unsafe { (*face).face_flags } & FT_FACE_FLAG_MULTIPLE_MASTERS != 0;
        if name.is_null() || is_variable {
            unsafe { FT_Done_Face(face) };
            return;
        }
        let name = unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .into_owned();
        self.faces.push(Face {
            face,
            name,
            load_flags: load_flags(&data),
            _data: data,
        });
    }

    /// The font with this PostScript name.
    pub fn find(&self, name: &str) -> Option<HintedFont> {
        let face = self.faces.iter().position(|face| face.name == name)?;
        Some(HintedFont {
            face,
            embolden: false,
        })
    }

    fn glyph_for_char(&self, font: HintedFont, ch: char) -> Option<u32> {
        let glyph = unsafe { FT_Get_Char_Index(self.faces[font.face].face, FT_ULong::from(ch as u32)) };
        (glyph != 0).then_some(glyph)
    }

    fn load(&mut self, font: HintedFont, size: FT_F26Dot6, glyph: u32) -> Option<FT_GlyphSlot> {
        let Face {
            face, load_flags, ..
        } = self.faces[font.face];
        unsafe {
            if FT_Set_Char_Size(face, size, 0, 72, 72) != 0
                || FT_Load_Glyph(face, glyph, load_flags) != 0
            {
                return None;
            }
            let slot = (*face).glyph;
            ((*slot).format == FT_GLYPH_FORMAT_OUTLINE).then_some(slot)
        }
    }

    /// How far a glyph moves the pen, in whole pixels.
    pub fn advance(&mut self, font: HintedFont, font_size: Pixels, glyph: u32) -> Option<f32> {
        let size = fixed(font_size.as_f32());
        if let Some(advance) = self.advances.get(&(font.face, size, glyph)) {
            return *advance;
        }
        let advance = self
            .load(font, size, glyph)
            .map(|slot| (unsafe { (*slot).advance.x } as f32 / 64.).round());
        self.advances.insert((font.face, size, glyph), advance);
        advance
    }

    /// `None` leaves the glyph to the platform. A blank glyph has empty bounds.
    pub fn rasterize(
        &mut self,
        font: HintedFont,
        params: &RenderGlyphParams,
    ) -> Option<HintedGlyph> {
        let font_size = fixed(params.font_size.as_f32() * params.scale_factor);
        let slot = self.load(font, font_size, params.glyph_id.0)?;
        let outline = unsafe { &raw mut (*slot).outline };
        if font.embolden {
            unsafe { FT_Outline_Embolden(outline, font_size / EMBOLDEN) };
        }
        let samples: &[FT_Pos] = if params.subpixel_rendering {
            // Blue first. Blue sits right of the pixel's middle, red left of it.
            &[-THIRD, 0, THIRD]
        } else {
            &[0]
        };
        let bytes = if params.subpixel_rendering { 4 } else { 1 };

        let mut ink = MaybeUninit::<FT_BBox>::uninit();
        let ink = unsafe {
            FT_Outline_Get_CBox(outline, ink.as_mut_ptr());
            ink.assume_init()
        };
        let reach = samples[samples.len() - 1];
        // The caller asks for one of a few positions between two pixels. At a whole
        // scale those come from centered text, and go to the nearest pixel. At
        // others the line has them, and evenly spaced letters matter more.
        let variant = FT_Pos::from(params.subpixel_variant.x);
        let variants = FT_Pos::from(gpui::SUBPIXEL_VARIANTS_X);
        let offset = if params.scale_factor.fract() == 0. {
            (variant * 2 / variants) * 64
        } else {
            variant * 64 / variants
        };
        unsafe { FT_Outline_Translate(outline, offset, 0) };
        let ink = FT_BBox {
            xMin: ink.xMin + offset,
            xMax: ink.xMax + offset,
            ..ink
        };
        let left = (ink.xMin - reach) >> 6;
        let right = (ink.xMax + reach + 63) >> 6;
        let bottom = ink.yMin >> 6;
        let top = (ink.yMax + 63) >> 6;
        if ink.xMin >= ink.xMax || ink.yMin >= ink.yMax {
            return Some(HintedGlyph {
                bounds: Bounds::default(),
                pixels: Vec::new(),
            });
        }
        let width = (right - left) as usize;
        let height = (top - bottom) as usize;

        let mut pixels = vec![0; width * height * bytes];
        let mut channel = vec![0u8; width * height];
        unsafe { FT_Outline_Translate(outline, -left * 64, -bottom * 64) };
        let mut shifted = 0;
        for (ix, &sample) in samples.iter().enumerate() {
            channel.fill(0);
            let bitmap = FT_Bitmap {
                rows: height as _,
                width: width as _,
                pitch: width as _,
                buffer: channel.as_mut_ptr(),
                num_grays: 256,
                pixel_mode: FT_PIXEL_MODE_GRAY as _,
                palette_mode: 0,
                palette: std::ptr::null_mut(),
            };
            let error = unsafe {
                FT_Outline_Translate(outline, sample - shifted, 0);
                FT_Outline_Get_Bitmap(self.library, outline, &bitmap)
            };
            shifted = sample;
            if error != 0 {
                return None;
            }
            for (pixel, coverage) in pixels.chunks_exact_mut(bytes).zip(&channel) {
                pixel[ix] = *coverage;
            }
        }

        Some(HintedGlyph {
            bounds: Bounds {
                origin: point(
                    DevicePixels(left as i32),
                    DevicePixels(-(top as i32)),
                ),
                size: size(DevicePixels(width as i32), DevicePixels(height as i32)),
            },
            pixels,
        })
    }

    /// Places the glyphs of a line at whole pixels and returns its new width.
    ///
    /// `runs` are in visual order, and `face` finds the hinted font of a run.
    /// Glyphs of other fonts keep their advances, rounded. Kerning goes, as it
    /// does in Java.
    pub fn snap(
        &mut self,
        text: &str,
        font_size: Pixels,
        runs: &mut [ShapedRun],
        width: Pixels,
        face: impl Fn(FontId) -> Option<HintedFont>,
    ) -> Pixels {
        let Some(first) = runs.iter().find_map(|run| face(run.font_id)) else {
            return width;
        };
        let tab = self
            .glyph_for_char(first, ' ')
            .and_then(|space| self.advance(first, font_size, space))
            .map_or(0., |space| space * 4.);
        let starts: Vec<f32> = runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.position.x.as_f32()))
            .chain([width.as_f32()])
            .collect();
        let mut pen = starts[0].round();
        let mut placed_before = pen;
        let mut ix = 0;
        for run in runs {
            let font = face(run.font_id);
            run.glyphs = std::mem::take(&mut run.glyphs)
                .into_iter()
                .map(|mut glyph| {
                    let gap = starts[ix + 1] - starts[ix];
                    let is_tab = text.as_bytes().get(glyph.index) == Some(&b'\t');
                    let advance = font.and_then(|font| self.advance(font, font_size, glyph.id.0));
                    let mut x = pen;
                    if is_tab && tab > 0. {
                        pen = ((pen / tab).floor() + 1.) * tab;
                    } else if advance == Some(0.) && ix > 0 {
                        // A mark keeps its place on the letter before it.
                        x = placed_before + starts[ix] - starts[ix - 1];
                    } else {
                        pen += advance.unwrap_or(gap.round());
                    }
                    ix += 1;
                    placed_before = x;
                    glyph.position.x = px(x);
                    glyph
                })
                .collect();
        }
        px(pen)
    }
}

fn fixed(pixels: f32) -> FT_F26Dot6 {
    (pixels * 64.).round() as FT_F26Dot6
}

/// TrueType fonts with instructions run them. The rest get FreeType's light
/// hinting, which only moves outlines vertically.
fn load_flags(font: &[u8]) -> FT_Int32 {
    // The table directory: a header of 12 bytes, then 16 per table, tag first.
    let has_instructions = font
        .get(12..)
        .unwrap_or_default()
        .chunks_exact(16)
        .take(font.get(5).copied().unwrap_or(0).into())
        .any(|table| table.starts_with(b"fpgm"));
    FT_LOAD_NO_BITMAP
        | if has_instructions {
            FT_LOAD_TARGET_LCD
        } else {
            FT_LOAD_TARGET_LIGHT
        }
}
