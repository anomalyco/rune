//! iOS: a colour glyph drawn by Core Text, for `sbix` images `skrifa` has no decoder for. Apple's
//! emoji font on iOS stores each image in a compressed format of Apple's own (`emjc`), which Core
//! Text reads. Core Text is handed the font's bytes as they already sit in memory: no file is
//! opened, and Rune hands the bytes over without copying. The glyph is drawn into a Core Graphics
//! bitmap context and converted to straight RGBA8.

#![allow(unsafe_code)]

use rune_objc::core_graphics::{CGColorSpace, CGContext, CGImageAlphaInfo};
use rune_objc::core_text::{
    CTFont, CTFontDescriptor, CTFontOrientation, create_font_descriptors_from_data,
};
use rune_objc::{CGFloat, CGPoint, CfRef};
use rune_svg::Placement;

use crate::fonts::blob::FontBlob as Blob;
use crate::raster::apple_cf;

/// The widest and tallest image drawn, in pixels, as for a COLR glyph: a larger glyph has none.
const MAX_SIDE: usize = 1024;

/// Clear pixels left around the glyph's bounds on each side.
const MARGIN: f64 = 1.0;

/// One face of a font as Core Text opened it from the font's bytes. It holds the descriptor
/// alone: a font is made from it at the size of each glyph drawn. Core Text reads the bytes
/// in place, so what a face adds to memory is what Core Text keeps for the font it parsed.
pub struct Face {
    descriptor: CfRef<CTFontDescriptor>,
}

impl Face {
    /// Face `index` of the font file in `blob`, or `None` when Core Text finds no such face in it.
    pub fn open(blob: &Blob, index: u32) -> Option<Face> {
        let data = apple_cf::font_data(blob)?;
        // The descriptor at `index` is taken as the file's face `index`. Core Text doesn't
        // document the array's order; this assumes it is the order of the faces in the file.
        let descriptors = create_font_descriptors_from_data(&data)?;
        let raw = descriptors.get_raw(index as usize)?;
        // SAFETY: `data` is a live `CFData`, which Core Text keeps for as long as a descriptor
        // or font made from it reads the bytes. Core Text documents the returned array as
        // holding `CTFontDescriptor` elements; `CFArrayGetValueAtIndex` follows the Get Rule.
        let descriptor = unsafe { CfRef::from_get_rule(raw.cast::<CTFontDescriptor>()) }?;
        Some(Face { descriptor })
    }
}

/// `glyph` of `face` as an image `size` px tall: straight RGBA8, rows top first, with its
/// placement about the pen. `None` when the glyph has no bounds or is too large to draw.
pub fn rasterize_rgba(face: &Face, glyph: u16, size: f32) -> Option<(Vec<u8>, Placement)> {
    if !size.is_finite() || size <= 0.0 {
        return None;
    }
    let font = CTFont::with_font_descriptor(&face.descriptor, size as CGFloat, None)?;
    let bounds = font.bounding_rects_for_glyphs(CTFontOrientation::Default, &[glyph], None);
    if !(bounds.origin.x.is_finite()
        && bounds.origin.y.is_finite()
        && bounds.size.width.is_finite()
        && bounds.size.height.is_finite()
        && bounds.size.width > 0.0
        && bounds.size.height > 0.0)
    {
        return None;
    }
    // The bitmap is the glyph's bounds rounded out to whole pixels and then one pixel more on
    // each side, so that an edge Core Text antialiases past the bounds isn't cut off. Its
    // corner sits that pixel outside the bounds: hence the margin taken off here, and the
    // glyph drawn that far in from the bitmap's corner below.
    let (x0, y0) = (bounds.origin.x.floor() - MARGIN, bounds.origin.y.floor() - MARGIN);
    let x1 = (bounds.origin.x + bounds.size.width).ceil() + MARGIN;
    let y1 = (bounds.origin.y + bounds.size.height).ceil() + MARGIN;
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    let mut data = vec![0u8; w * h * 4];
    let space = CGColorSpace::srgb()?;
    // SAFETY: `data` is `h` rows of `w` four-byte pixels, matching the bitmap layout passed to
    // `CGContext::new_bitmap`, and `context` is dropped before `data` is read or unpremultiplied.
    let context = unsafe {
        CGContext::new_bitmap(
            data.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    // The pen, in the bitmap's own coordinates: its origin is the bottom-left pixel, y up.
    let at = CGPoint::new(-x0, -y0);
    font.draw_glyphs(&[glyph], &[at], &context);
    drop(context);
    super::unpremultiply_rgba(&mut data);
    // The bitmap's first row in memory is its top one, `h` pixels above its bottom edge at `y0`.
    Some((data, Placement { left: x0 as i32, top: y1 as i32, width: w as u32, height: h as u32 }))
}
