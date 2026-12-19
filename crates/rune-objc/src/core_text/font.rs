//! Ergonomic [`CfRef`] wrapper over [`CTFont`].

use core::ffi::{c_double, c_uint};
use core::ptr;

use crate::cf::{
    CFArray, CFDictionary, CFIndex, CFRange, CFString, CFStringRef, CFType, CFTypeID, CfRef,
    UniChar,
};
#[cfg(feature = "core-graphics")]
use crate::core_graphics::{CGContext, CGFont, CGPath};
use crate::macros::opt_ptr;
#[cfg(feature = "core-graphics")]
use crate::runtime::CGPoint;
use crate::runtime::{CGAffineTransform, CGFloat, CGRect, CGSize};

use super::sys::{
    CTFont, CTFontCopyAttribute, CTFontCopyAvailableTables,
    CTFontCopyDefaultCascadeListForLanguages, CTFontCopyDisplayName, CTFontCopyFamilyName,
    CTFontCopyFontDescriptor, CTFontCopyFullName, CTFontCopyPostScriptName, CTFontCopyTraits,
    CTFontCopyVariationAxes, CTFontCreateCopyWithAttributes, CTFontCreateCopyWithFamily,
    CTFontCreateCopyWithSymbolicTraits, CTFontCreateForString, CTFontCreateForStringWithLanguage,
    CTFontCreateUIFontForLanguage, CTFontCreateWithFontDescriptor, CTFontCreateWithName,
    CTFontDescriptor, CTFontGetAdvancesForGlyphs, CTFontGetAscent, CTFontGetBoundingBox,
    CTFontGetBoundingRectsForGlyphs, CTFontGetCapHeight, CTFontGetDescent, CTFontGetGlyphCount,
    CTFontGetGlyphsForCharacters, CTFontGetLeading, CTFontGetMatrix, CTFontGetSize,
    CTFontGetSlantAngle, CTFontGetSymbolicTraits, CTFontGetTypeID, CTFontGetUnderlinePosition,
    CTFontGetUnderlineThickness, CTFontGetUnitsPerEm, CTFontGetXHeight,
};
#[cfg(feature = "core-graphics")]
use super::sys::{CTFontCopyGraphicsFont, CTFontCreatePathForGlyph, CTFontDrawGlyphs};
use super::types::{
    CGGlyph, CTFontOrientation, CTFontSymbolicTraits, CTFontTableOptions, CTFontUIFontType,
    has_non_hvgl_outline_tags, has_supported_outline_tags,
};

fn check_string_range(utf16_len: usize, range: CFRange) {
    assert!(
        range.location >= 0 && range.length >= 0,
        "CFRange must have non-negative location and length"
    );
    let loc = usize::try_from(range.location).unwrap_or(usize::MAX);
    let len = usize::try_from(range.length).unwrap_or(usize::MAX);
    assert!(
        loc.checked_add(len).is_some_and(|end| end <= utf16_len),
        "CFRange exceeds CFString UTF-16 length"
    );
}

impl CTFont {
    /// Returns the CoreFoundation runtime type ID for `CTFont`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CTFontGetTypeID() }
    }

    /// Creates a font by PostScript or full name (`CTFontCreateWithName`).
    #[inline]
    pub fn with_name(
        name: &CFString,
        size: CGFloat,
        matrix: Option<&CGAffineTransform>,
    ) -> Option<CfRef<Self>> {
        // SAFETY: `name` is valid; `matrix` is null or a valid `CGAffineTransform`.
        let raw = unsafe { CTFontCreateWithName(ptr::from_ref(name), size, opt_ptr(matrix)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a font matching `descriptor` (`CTFontCreateWithFontDescriptor`).
    #[inline]
    pub fn with_font_descriptor(
        descriptor: &CTFontDescriptor,
        size: CGFloat,
        matrix: Option<&CGAffineTransform>,
    ) -> Option<CfRef<Self>> {
        // SAFETY: `descriptor` is valid; `matrix` is null or a valid `CGAffineTransform`.
        let raw = unsafe {
            CTFontCreateWithFontDescriptor(ptr::from_ref(descriptor), size, opt_ptr(matrix))
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a system UI font for `ui_type` and optional BCP-47 `language`.
    #[inline]
    pub fn new_ui_font_for_language(
        ui_type: CTFontUIFontType,
        size: CGFloat,
        language: Option<&CFString>,
    ) -> Option<CfRef<Self>> {
        // SAFETY: `language` is null or a valid `CFString`.
        let raw = unsafe { CTFontCreateUIFontForLanguage(ui_type, size, opt_ptr(language)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a copy of this font with updated `size`, `matrix`, and/or `attributes`.
    #[inline]
    pub fn copy_with_attributes(
        &self,
        size: CGFloat,
        matrix: Option<&CGAffineTransform>,
        attributes: Option<&CTFontDescriptor>,
    ) -> Option<CfRef<Self>> {
        // SAFETY: `self`, `matrix`, and `attributes` are valid (or null when `None`).
        let raw = unsafe {
            CTFontCreateCopyWithAttributes(
                ptr::from_ref(self),
                size,
                opt_ptr(matrix),
                opt_ptr(attributes),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a copy of this font matching the masked symbolic traits.
    #[inline]
    pub fn copy_with_symbolic_traits(
        &self,
        size: CGFloat,
        matrix: Option<&CGAffineTransform>,
        value: CTFontSymbolicTraits,
        mask: CTFontSymbolicTraits,
    ) -> Option<CfRef<Self>> {
        // SAFETY: `self` is valid; `matrix` is null or valid.
        let raw = unsafe {
            CTFontCreateCopyWithSymbolicTraits(
                ptr::from_ref(self),
                size,
                opt_ptr(matrix),
                value,
                mask,
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a copy of this font in `family`.
    #[inline]
    pub fn copy_with_family(
        &self,
        size: CGFloat,
        matrix: Option<&CGAffineTransform>,
        family: &CFString,
    ) -> Option<CfRef<Self>> {
        // SAFETY: `self` and `family` are valid; `matrix` is null or valid.
        let raw = unsafe {
            CTFontCreateCopyWithFamily(
                ptr::from_ref(self),
                size,
                opt_ptr(matrix),
                ptr::from_ref(family),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Resolves a fallback font covering `range` of `string` (`CTFontCreateForString`).
    ///
    /// # Panics
    ///
    /// Panics if `range` is out of bounds for `string.utf16_len()`.
    #[inline]
    pub fn for_string(&self, string: &CFString, range: CFRange) -> Option<CfRef<Self>> {
        check_string_range(string.utf16_len(), range);
        // SAFETY: `self` and `string` are valid and `range` was verified in bounds.
        let raw =
            unsafe { CTFontCreateForString(ptr::from_ref(self), ptr::from_ref(string), range) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Resolves a language-aware fallback font covering `range` of `string`.
    ///
    /// # Panics
    ///
    /// Panics if `range` is out of bounds for `string.utf16_len()`.
    #[inline]
    pub fn for_string_with_language(
        &self,
        string: &CFString,
        range: CFRange,
        language: Option<&CFString>,
    ) -> Option<CfRef<Self>> {
        check_string_range(string.utf16_len(), range);
        // SAFETY: `self` and `string` are valid, `range` is in bounds, `language` is null or valid.
        let raw = unsafe {
            CTFontCreateForStringWithLanguage(
                ptr::from_ref(self),
                ptr::from_ref(string),
                range,
                opt_ptr(language),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies the normalized [`CTFontDescriptor`] describing this font.
    #[inline]
    pub fn copy_font_descriptor(&self) -> Option<CfRef<CTFontDescriptor>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTFontCopyFontDescriptor(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies a font attribute value by `kCTFont*Attribute` key.
    ///
    /// # Safety
    ///
    /// `attribute` must be a valid, non-null `CFStringRef`.
    #[inline]
    pub unsafe fn copy_attribute(&self, attribute: CFStringRef) -> Option<CfRef<CFType>> {
        // SAFETY: `self` is valid; caller guarantees `attribute` is valid.
        let raw = unsafe { CTFontCopyAttribute(ptr::from_ref(self), attribute) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw.cast::<CFType>()) }
    }

    /// Copies the font's PostScript name (returns `None` if absent).
    #[inline]
    pub fn copy_post_script_name(&self) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTFontCopyPostScriptName(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule (nullable for nameless fonts).
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies the font's family name (returns `None` for fonts lacking a `name` table entry).
    #[inline]
    pub fn copy_family_name(&self) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTFontCopyFamilyName(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule (nullable for nameless fonts).
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies the font's full name (returns `None` if absent).
    #[inline]
    pub fn copy_full_name(&self) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTFontCopyFullName(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies the font's localized display name (returns `None` if absent).
    #[inline]
    pub fn copy_display_name(&self) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTFontCopyDisplayName(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies the font's traits dictionary.
    #[inline]
    pub fn copy_traits(&self) -> Option<CfRef<CFDictionary>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTFontCopyTraits(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies the font's variation axes array, if it is a variable font.
    #[inline]
    pub fn copy_variation_axes(&self) -> Option<CfRef<CFArray>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTFontCopyVariationAxes(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies the font's available SFNT table tags (`CTFontCopyAvailableTables`).
    ///
    /// Each element of the returned `CFArray` is a raw `CTFontTableTag` cast directly to
    /// `const void *` (not a CoreFoundation object pointer); inspect entries with
    /// `CFArray::get_raw` and do not pass them to `CFGetTypeID` or `CfRef`.
    #[inline]
    pub fn copy_available_tables(&self, options: CTFontTableOptions) -> Option<CfRef<CFArray>> {
        // SAFETY: `self` is valid and `options` is a `CTFontTableOptions` bitfield.
        let raw = unsafe { CTFontCopyAvailableTables(ptr::from_ref(self), options) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule (nullable when absent); `CfRef`
        // releases it with `CFRelease` on drop.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns `true` if this font exposes at least one supported SFNT outline table
    /// (`glyf`, `CFF `, `CFF2`, or `hvgl`) via `CTFontCopyAvailableTables`.
    #[inline]
    pub fn has_supported_outlines(&self) -> bool {
        let Some(tables) = self.copy_available_tables(CTFontTableOptions::NoOptions) else {
            return false;
        };
        has_supported_outline_tags((0..tables.len()).filter_map(|i| {
            // `CTFontCopyAvailableTables` packs `u32` table tags zero-extended into pointer slots.
            u32::try_from(tables.get_raw(i)?.addr()).ok()
        }))
    }

    /// Returns `true` if `CTFontCopyAvailableTables` exposes `glyf`, `CFF `, or `CFF2` without
    /// `hvgl`.
    #[inline]
    pub fn has_non_hvgl_outlines(&self) -> bool {
        let Some(tables) = self.copy_available_tables(CTFontTableOptions::NoOptions) else {
            return false;
        };
        has_non_hvgl_outline_tags((0..tables.len()).filter_map(|i| {
            // `CTFontCopyAvailableTables` packs `u32` table tags zero-extended into pointer slots.
            u32::try_from(tables.get_raw(i)?.addr()).ok()
        }))
    }

    /// Copies the default fallback cascade list (`CFArray` of `CTFontDescriptor`).
    ///
    /// # Safety
    ///
    /// If `languages` is `Some`, every element in the `CFArray` must be a valid
    /// `CFString` BCP-47 language identifier (matching
    /// `CTFontCopyDefaultCascadeListForLanguages`).
    #[inline]
    pub unsafe fn copy_default_cascade_list_for_languages(
        &self,
        languages: Option<&CFArray>,
    ) -> Option<CfRef<CFArray>> {
        // SAFETY: `self` is valid; caller guarantees `languages` elements are `CFString`s.
        let raw = unsafe {
            CTFontCopyDefaultCascadeListForLanguages(ptr::from_ref(self), opt_ptr(languages))
        };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns the point size of the font.
    #[inline]
    pub fn size(&self) -> CGFloat {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetSize(ptr::from_ref(self)) }
    }

    /// Returns the font's transformation matrix.
    #[inline]
    pub fn matrix(&self) -> CGAffineTransform {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetMatrix(ptr::from_ref(self)) }
    }

    /// Returns the font's symbolic traits.
    #[inline]
    pub fn symbolic_traits(&self) -> CTFontSymbolicTraits {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetSymbolicTraits(ptr::from_ref(self)) }
    }

    /// Returns the font's scaled ascent metric.
    #[inline]
    pub fn ascent(&self) -> CGFloat {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetAscent(ptr::from_ref(self)) }
    }

    /// Returns the font's scaled descent metric.
    #[inline]
    pub fn descent(&self) -> CGFloat {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetDescent(ptr::from_ref(self)) }
    }

    /// Returns the font's scaled leading metric.
    #[inline]
    pub fn leading(&self) -> CGFloat {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetLeading(ptr::from_ref(self)) }
    }

    /// Returns the font's units-per-em value.
    #[inline]
    pub fn units_per_em(&self) -> c_uint {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetUnitsPerEm(ptr::from_ref(self)) }
    }

    /// Returns the number of glyphs in the font.
    #[inline]
    pub fn glyph_count(&self) -> CFIndex {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetGlyphCount(ptr::from_ref(self)) }
    }

    /// Returns the font's scaled bounding box.
    #[inline]
    pub fn bounding_box(&self) -> CGRect {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetBoundingBox(ptr::from_ref(self)) }
    }

    /// Returns the scaled underline position.
    #[inline]
    pub fn underline_position(&self) -> CGFloat {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetUnderlinePosition(ptr::from_ref(self)) }
    }

    /// Returns the scaled underline thickness.
    #[inline]
    pub fn underline_thickness(&self) -> CGFloat {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetUnderlineThickness(ptr::from_ref(self)) }
    }

    /// Returns the slant angle in degrees.
    #[inline]
    pub fn slant_angle(&self) -> CGFloat {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetSlantAngle(ptr::from_ref(self)) }
    }

    /// Returns the scaled cap height.
    #[inline]
    pub fn cap_height(&self) -> CGFloat {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetCapHeight(ptr::from_ref(self)) }
    }

    /// Returns the scaled x-height.
    #[inline]
    pub fn x_height(&self) -> CGFloat {
        // SAFETY: `self` is valid.
        unsafe { CTFontGetXHeight(ptr::from_ref(self)) }
    }

    /// Maps UTF-16 `characters` to glyph IDs in `glyphs`, returning `true` if
    /// every character was mapped (`CTFontGetGlyphsForCharacters`).
    ///
    /// # Panics
    ///
    /// Panics if `glyphs.len() < characters.len()` or length exceeds `CFIndex::MAX`.
    #[inline]
    pub fn glyphs_for_characters(&self, characters: &[UniChar], glyphs: &mut [CGGlyph]) -> bool {
        assert!(
            glyphs.len() >= characters.len(),
            "glyphs buffer is shorter than characters"
        );
        if characters.is_empty() {
            return true;
        }
        let count = CFIndex::try_from(characters.len()).expect("count exceeds CFIndex::MAX");
        // SAFETY: Both slices cover at least `count` elements.
        unsafe {
            CTFontGetGlyphsForCharacters(
                ptr::from_ref(self),
                characters.as_ptr(),
                glyphs.as_mut_ptr(),
                count,
            )
        }
    }

    /// Returns the overall bounding rectangle for `glyphs`, optionally writing
    /// per-glyph bounds into `bounding_rects`.
    ///
    /// # Panics
    ///
    /// Panics if `bounding_rects` is `Some` and shorter than `glyphs`.
    #[inline]
    pub fn bounding_rects_for_glyphs(
        &self,
        orientation: CTFontOrientation,
        glyphs: &[CGGlyph],
        bounding_rects: Option<&mut [CGRect]>,
    ) -> CGRect {
        if glyphs.is_empty() {
            return CGRect::default();
        }
        let out_ptr = match bounding_rects {
            Some(buf) => {
                assert!(
                    buf.len() >= glyphs.len(),
                    "bounding_rects buffer is shorter than glyphs"
                );
                buf.as_mut_ptr()
            }
            None => ptr::null_mut(),
        };
        let count = CFIndex::try_from(glyphs.len()).expect("count exceeds CFIndex::MAX");
        // SAFETY: `glyphs` has `count` elements; `out_ptr` is null or has `>= count` elements.
        unsafe {
            CTFontGetBoundingRectsForGlyphs(
                ptr::from_ref(self),
                orientation,
                glyphs.as_ptr(),
                out_ptr,
                count,
            )
        }
    }

    /// Returns the total advance for `glyphs`, optionally writing per-glyph
    /// advances into `advances`.
    ///
    /// # Panics
    ///
    /// Panics if `advances` is `Some` and shorter than `glyphs`.
    #[inline]
    pub fn advances_for_glyphs(
        &self,
        orientation: CTFontOrientation,
        glyphs: &[CGGlyph],
        advances: Option<&mut [CGSize]>,
    ) -> c_double {
        if glyphs.is_empty() {
            return 0.0;
        }
        let out_ptr = match advances {
            Some(buf) => {
                assert!(
                    buf.len() >= glyphs.len(),
                    "advances buffer is shorter than glyphs"
                );
                buf.as_mut_ptr()
            }
            None => ptr::null_mut(),
        };
        let count = CFIndex::try_from(glyphs.len()).expect("count exceeds CFIndex::MAX");
        // SAFETY: `glyphs` has `count` elements; `out_ptr` is null or has `>= count` elements.
        unsafe {
            CTFontGetAdvancesForGlyphs(
                ptr::from_ref(self),
                orientation,
                glyphs.as_ptr(),
                out_ptr,
                count,
            )
        }
    }

    /// Copies the underlying `CGFont` and any additional font attributes
    /// (`CTFontCopyGraphicsFont`; requires `core-graphics`).
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn copy_graphics_font(&self) -> (Option<CfRef<CGFont>>, Option<CfRef<CTFontDescriptor>>) {
        let mut attrs = ptr::null();
        // SAFETY: `self` is valid and `attrs` is a writable out-pointer.
        let raw = unsafe { CTFontCopyGraphicsFont(ptr::from_ref(self), &raw mut attrs) };
        // SAFETY: Both `raw` and `attrs` (when non-null) are `+1` retained per the Copy Rule.
        unsafe { (CfRef::from_create_rule(raw), CfRef::from_create_rule(attrs)) }
    }

    /// Creates a `CGPath` outline for `glyph` (`CTFontCreatePathForGlyph`;
    /// requires `core-graphics`). Returns `None` for glyphs without outlines.
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn create_path_for_glyph(
        &self,
        glyph: CGGlyph,
        matrix: Option<&CGAffineTransform>,
    ) -> Option<CfRef<CGPath>> {
        // SAFETY: `self` is valid; `matrix` is null or valid.
        let raw = unsafe { CTFontCreatePathForGlyph(ptr::from_ref(self), glyph, opt_ptr(matrix)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Draws `glyphs` at `positions` into `context` (`CTFontDrawGlyphs`;
    /// requires `core-graphics`).
    ///
    /// # Panics
    ///
    /// Panics if `glyphs.len() != positions.len()`.
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn draw_glyphs(&self, glyphs: &[CGGlyph], positions: &[CGPoint], context: &CGContext) {
        assert_eq!(
            glyphs.len(),
            positions.len(),
            "glyphs and positions must have equal length"
        );
        if glyphs.is_empty() {
            return;
        }
        // SAFETY: Both slices have equal non-zero length and `self`/`context` are valid.
        unsafe {
            CTFontDrawGlyphs(
                ptr::from_ref(self),
                glyphs.as_ptr(),
                positions.as_ptr(),
                glyphs.len(),
                ptr::from_ref(context),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_text::{
        CTFontTableTag, is_supported_outline_table_tag, kCTFontTableCFF, kCTFontTableCFF2,
        kCTFontTableGlyf, kCTFontTableHvgl,
    };

    const CMAP: CTFontTableTag = u32::from_be_bytes(*b"cmap");
    const HEAD: CTFontTableTag = u32::from_be_bytes(*b"head");

    #[test]
    fn supported_outline_table_tags_match_glyf_cff_cff2_and_hvgl() {
        assert!(is_supported_outline_table_tag(kCTFontTableGlyf));
        assert!(is_supported_outline_table_tag(kCTFontTableCFF));
        assert!(is_supported_outline_table_tag(kCTFontTableCFF2));
        assert!(is_supported_outline_table_tag(kCTFontTableHvgl));
        assert!(!is_supported_outline_table_tag(CMAP));
        assert!(!is_supported_outline_table_tag(0));

        assert!(has_supported_outline_tags([CMAP, kCTFontTableGlyf, HEAD]));
        assert!(has_supported_outline_tags([kCTFontTableCFF]));
        assert!(has_supported_outline_tags([HEAD, kCTFontTableCFF2]));
        assert!(has_supported_outline_tags([
            kCTFontTableHvgl,
            kCTFontTableGlyf
        ]));
        assert!(has_supported_outline_tags([kCTFontTableHvgl]));
        assert!(has_supported_outline_tags([CMAP, HEAD, kCTFontTableHvgl]));
        assert!(!has_supported_outline_tags([CMAP, HEAD]));
        assert!(!has_supported_outline_tags(core::iter::empty()));

        assert!(has_non_hvgl_outline_tags([CMAP, kCTFontTableCFF]));
        assert!(has_non_hvgl_outline_tags([kCTFontTableGlyf]));
        assert!(has_non_hvgl_outline_tags([kCTFontTableCFF2]));
        assert!(!has_non_hvgl_outline_tags([CMAP, kCTFontTableHvgl]));
        assert!(!has_non_hvgl_outline_tags([
            kCTFontTableHvgl,
            kCTFontTableGlyf
        ]));
        assert!(!has_non_hvgl_outline_tags([CMAP, HEAD]));
        assert!(!has_non_hvgl_outline_tags(core::iter::empty()));
    }

    #[test]
    fn system_ui_font_reports_available_tables_and_supported_outlines() {
        let font = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 16.0, None)
            .expect("system UI font");
        let tables = font
            .copy_available_tables(CTFontTableOptions::NoOptions)
            .expect("available tables");
        assert!(!tables.is_empty());
        assert!(font.has_supported_outlines());
    }
}
