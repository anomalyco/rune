//! Ergonomic [`CfRef`] wrappers over `CTLine`, `CTRun`, and `CTTypesetter`.

use core::ffi::c_double;
use core::ptr;

use crate::cf::{CFArray, CFAttributedString, CFDictionary, CFIndex, CFRange, CFTypeID, CfRef};
#[cfg(feature = "core-graphics")]
use crate::core_graphics::CGContext;
use crate::macros::opt_ptr;
use crate::runtime::{CGAffineTransform, CGFloat, CGPoint, CGRect, CGSize};

use super::sys::{
    CTLine, CTLineCreateWithAttributedString, CTLineGetBoundsWithOptions, CTLineGetGlyphCount,
    CTLineGetGlyphRuns, CTLineGetOffsetForStringIndex, CTLineGetPenOffsetForFlush,
    CTLineGetStringIndexForPosition, CTLineGetStringRange, CTLineGetTypeID,
    CTLineGetTypographicBounds, CTRun, CTRunGetAdvances, CTRunGetAdvancesPtr, CTRunGetAttributes,
    CTRunGetGlyphCount, CTRunGetGlyphs, CTRunGetGlyphsPtr, CTRunGetPositions, CTRunGetPositionsPtr,
    CTRunGetStatus, CTRunGetStringIndices, CTRunGetStringIndicesPtr, CTRunGetStringRange,
    CTRunGetTextMatrix, CTRunGetTypeID, CTRunGetTypographicBounds, CTTypesetter,
    CTTypesetterCreateLine, CTTypesetterCreateLineWithOffset,
    CTTypesetterCreateWithAttributedString, CTTypesetterCreateWithAttributedStringAndOptions,
    CTTypesetterGetTypeID, CTTypesetterSuggestClusterBreak,
    CTTypesetterSuggestClusterBreakWithOffset, CTTypesetterSuggestLineBreak,
    CTTypesetterSuggestLineBreakWithOffset,
};
#[cfg(feature = "core-graphics")]
use super::sys::{CTLineDraw, CTRunDraw};
use super::types::{CGGlyph, CTLineBoundsOptions, CTRunStatus};

/// Validates a `CTRun` `CFRange` (where `length == 0` means to end of run)
/// against `total` and `buf_len`, returning the resolved element count.
fn validate_run_range(total: CFIndex, range: CFRange, buf_len: usize) -> usize {
    assert!(
        range.location >= 0 && range.length >= 0,
        "CTRun range must have non-negative location and length"
    );
    let total_usize = usize::try_from(total).unwrap_or(0);
    let loc = usize::try_from(range.location).unwrap_or(usize::MAX);
    assert!(loc <= total_usize, "CTRun range location out of bounds");
    let count = if range.length == 0 {
        total_usize - loc
    } else {
        let len = usize::try_from(range.length).unwrap_or(usize::MAX);
        assert!(
            loc.checked_add(len).is_some_and(|end| end <= total_usize),
            "CTRun range exceeds glyph count"
        );
        len
    };
    assert!(
        buf_len >= count,
        "CTRun output buffer is shorter than requested range"
    );
    count
}

impl CTLine {
    /// Returns the CoreFoundation runtime type ID for `CTLine`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CTLineGetTypeID() }
    }

    /// Creates a line from `attr_string` (`CTLineCreateWithAttributedString`).
    #[inline]
    pub fn with_attributed_string(attr_string: &CFAttributedString) -> Option<CfRef<Self>> {
        // SAFETY: `attr_string` is valid.
        let raw = unsafe { CTLineCreateWithAttributedString(ptr::from_ref(attr_string)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns the total glyph count in the line.
    #[inline]
    pub fn glyph_count(&self) -> CFIndex {
        // SAFETY: `self` is valid.
        unsafe { CTLineGetGlyphCount(ptr::from_ref(self)) }
    }

    /// Returns a retained array of `CTRun`s in the line (`CTLineGetGlyphRuns`).
    #[inline]
    pub fn glyph_runs(&self) -> Option<CfRef<CFArray>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTLineGetGlyphRuns(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns the UTF-16 range of the originating string covered by this line.
    #[inline]
    pub fn string_range(&self) -> CFRange {
        // SAFETY: `self` is valid.
        unsafe { CTLineGetStringRange(ptr::from_ref(self)) }
    }

    /// Returns the pen offset for aligning this line with `flush_factor` inside `flush_width`.
    #[inline]
    pub fn pen_offset_for_flush(&self, flush_factor: CGFloat, flush_width: c_double) -> c_double {
        // SAFETY: `self` is valid.
        unsafe { CTLineGetPenOffsetForFlush(ptr::from_ref(self), flush_factor, flush_width) }
    }

    /// Returns the typographic width of the line, writing optional ascent,
    /// descent, and leading metrics.
    #[inline]
    pub fn typographic_bounds(
        &self,
        ascent: Option<&mut CGFloat>,
        descent: Option<&mut CGFloat>,
        leading: Option<&mut CGFloat>,
    ) -> c_double {
        let a = ascent.map_or(ptr::null_mut(), ptr::from_mut);
        let d = descent.map_or(ptr::null_mut(), ptr::from_mut);
        let l = leading.map_or(ptr::null_mut(), ptr::from_mut);
        // SAFETY: `self` is valid; each out-pointer is null or writable.
        unsafe { CTLineGetTypographicBounds(ptr::from_ref(self), a, d, l) }
    }

    /// Returns the bounding rectangle for the line using `options`.
    #[inline]
    pub fn bounds_with_options(&self, options: CTLineBoundsOptions) -> CGRect {
        // SAFETY: `self` is valid.
        unsafe { CTLineGetBoundsWithOptions(ptr::from_ref(self), options) }
    }

    /// Returns the UTF-16 string index closest to `position`.
    #[inline]
    pub fn string_index_for_position(&self, position: CGPoint) -> CFIndex {
        // SAFETY: `self` is valid.
        unsafe { CTLineGetStringIndexForPosition(ptr::from_ref(self), position) }
    }

    /// Returns the graphical x-offset for `char_index`, optionally writing the
    /// secondary offset for bidirectional boundaries.
    #[inline]
    pub fn offset_for_string_index(
        &self,
        char_index: CFIndex,
        secondary_offset: Option<&mut CGFloat>,
    ) -> CGFloat {
        let sec = secondary_offset.map_or(ptr::null_mut(), ptr::from_mut);
        // SAFETY: `self` is valid; `sec` is null or writable.
        unsafe { CTLineGetOffsetForStringIndex(ptr::from_ref(self), char_index, sec) }
    }

    /// Draws the complete line into `context` (requires `core-graphics`).
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn draw(&self, context: &CGContext) {
        // SAFETY: `self` and `context` are valid.
        unsafe { CTLineDraw(ptr::from_ref(self), ptr::from_ref(context)) };
    }
}

impl CTRun {
    /// Returns the CoreFoundation runtime type ID for `CTRun`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CTRunGetTypeID() }
    }

    /// Returns the glyph count in this run.
    #[inline]
    pub fn glyph_count(&self) -> CFIndex {
        // SAFETY: `self` is valid.
        unsafe { CTRunGetGlyphCount(ptr::from_ref(self)) }
    }

    /// Returns the retained attributes dictionary for this run (`CTRunGetAttributes`).
    #[inline]
    pub fn attributes(&self) -> Option<CfRef<CFDictionary>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTRunGetAttributes(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns the status flags for this run.
    #[inline]
    pub fn status(&self) -> CTRunStatus {
        // SAFETY: `self` is valid.
        unsafe { CTRunGetStatus(ptr::from_ref(self)) }
    }

    /// Returns a direct pointer to the run's glyph buffer if available, or null.
    #[inline]
    pub fn glyphs_ptr(&self) -> *const CGGlyph {
        // SAFETY: `self` is valid.
        unsafe { CTRunGetGlyphsPtr(ptr::from_ref(self)) }
    }

    /// Copies glyphs in `range` (with `length == 0` meaning to end of run) into `buffer`.
    ///
    /// # Panics
    ///
    /// Panics if `range` is out of bounds or `buffer` is too small.
    #[inline]
    pub fn glyphs(&self, range: CFRange, buffer: &mut [CGGlyph]) {
        if validate_run_range(self.glyph_count(), range, buffer.len()) == 0 {
            return;
        }
        // SAFETY: `range` and `buffer` length were validated above.
        unsafe { CTRunGetGlyphs(ptr::from_ref(self), range, buffer.as_mut_ptr()) };
    }

    /// Returns a direct pointer to the run's glyph positions if available, or null.
    #[inline]
    pub fn positions_ptr(&self) -> *const CGPoint {
        // SAFETY: `self` is valid.
        unsafe { CTRunGetPositionsPtr(ptr::from_ref(self)) }
    }

    /// Copies glyph positions in `range` into `buffer`.
    ///
    /// # Panics
    ///
    /// Panics if `range` is out of bounds or `buffer` is too small.
    #[inline]
    pub fn positions(&self, range: CFRange, buffer: &mut [CGPoint]) {
        if validate_run_range(self.glyph_count(), range, buffer.len()) == 0 {
            return;
        }
        // SAFETY: `range` and `buffer` length were validated above.
        unsafe { CTRunGetPositions(ptr::from_ref(self), range, buffer.as_mut_ptr()) };
    }

    /// Returns a direct pointer to the run's glyph advances if available, or null.
    #[inline]
    pub fn advances_ptr(&self) -> *const CGSize {
        // SAFETY: `self` is valid.
        unsafe { CTRunGetAdvancesPtr(ptr::from_ref(self)) }
    }

    /// Copies glyph advances in `range` into `buffer`.
    ///
    /// # Panics
    ///
    /// Panics if `range` is out of bounds or `buffer` is too small.
    #[inline]
    pub fn advances(&self, range: CFRange, buffer: &mut [CGSize]) {
        if validate_run_range(self.glyph_count(), range, buffer.len()) == 0 {
            return;
        }
        // SAFETY: `range` and `buffer` length were validated above.
        unsafe { CTRunGetAdvances(ptr::from_ref(self), range, buffer.as_mut_ptr()) };
    }

    /// Returns a direct pointer to the run's string indices if available, or null.
    #[inline]
    pub fn string_indices_ptr(&self) -> *const CFIndex {
        // SAFETY: `self` is valid.
        unsafe { CTRunGetStringIndicesPtr(ptr::from_ref(self)) }
    }

    /// Copies string indices in `range` into `buffer`.
    ///
    /// # Panics
    ///
    /// Panics if `range` is out of bounds or `buffer` is too small.
    #[inline]
    pub fn string_indices(&self, range: CFRange, buffer: &mut [CFIndex]) {
        if validate_run_range(self.glyph_count(), range, buffer.len()) == 0 {
            return;
        }
        // SAFETY: `range` and `buffer` length were validated above.
        unsafe { CTRunGetStringIndices(ptr::from_ref(self), range, buffer.as_mut_ptr()) };
    }

    /// Returns the UTF-16 string range spanned by this run.
    #[inline]
    pub fn string_range(&self) -> CFRange {
        // SAFETY: `self` is valid.
        unsafe { CTRunGetStringRange(ptr::from_ref(self)) }
    }

    /// Returns the typographic width of `range` in this run.
    ///
    /// # Panics
    ///
    /// Panics if `range` is out of bounds for `self.glyph_count()`.
    #[inline]
    pub fn typographic_bounds(
        &self,
        range: CFRange,
        ascent: Option<&mut CGFloat>,
        descent: Option<&mut CGFloat>,
        leading: Option<&mut CGFloat>,
    ) -> c_double {
        let _ = validate_run_range(self.glyph_count(), range, usize::MAX);
        let a = ascent.map_or(ptr::null_mut(), ptr::from_mut);
        let d = descent.map_or(ptr::null_mut(), ptr::from_mut);
        let l = leading.map_or(ptr::null_mut(), ptr::from_mut);
        // SAFETY: `self` is valid, `range` is in bounds, and each out-pointer is null or writable.
        unsafe { CTRunGetTypographicBounds(ptr::from_ref(self), range, a, d, l) }
    }

    /// Returns the text matrix used to generate the glyphs in this run.
    #[inline]
    pub fn text_matrix(&self) -> CGAffineTransform {
        // SAFETY: `self` is valid.
        unsafe { CTRunGetTextMatrix(ptr::from_ref(self)) }
    }

    /// Draws `range` of this run into `context` (requires `core-graphics`).
    ///
    /// # Panics
    ///
    /// Panics if `range` is out of bounds for `self.glyph_count()`.
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn draw(&self, context: &CGContext, range: CFRange) {
        let _ = validate_run_range(self.glyph_count(), range, usize::MAX);
        // SAFETY: `self` and `context` are valid and `range` is in bounds.
        unsafe { CTRunDraw(ptr::from_ref(self), ptr::from_ref(context), range) };
    }
}

impl CTTypesetter {
    /// Returns the CoreFoundation runtime type ID for `CTTypesetter`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CTTypesetterGetTypeID() }
    }

    /// Creates a typesetter for `string`.
    #[inline]
    pub fn with_attributed_string(string: &CFAttributedString) -> Option<CfRef<Self>> {
        // SAFETY: `string` is valid.
        let raw = unsafe { CTTypesetterCreateWithAttributedString(ptr::from_ref(string)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a typesetter for `string` with optional options dictionary.
    ///
    /// # Safety
    ///
    /// If `options` is `Some`, its keys must be valid `kCTTypesetterOption*` strings.
    #[inline]
    pub unsafe fn with_attributed_string_and_options(
        string: &CFAttributedString,
        options: Option<&CFDictionary>,
    ) -> Option<CfRef<Self>> {
        // SAFETY: `string` is valid; caller validates `options`.
        let raw = unsafe {
            CTTypesetterCreateWithAttributedStringAndOptions(
                ptr::from_ref(string),
                opt_ptr(options),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a line spanning `string_range`.
    ///
    /// # Safety
    ///
    /// `string_range` must lie within the backing `CFAttributedString`'s UTF-16 length.
    #[inline]
    pub unsafe fn line(&self, string_range: CFRange) -> Option<CfRef<CTLine>> {
        // SAFETY: `self` is valid; caller guarantees `string_range` is in bounds.
        let raw = unsafe { CTTypesetterCreateLine(ptr::from_ref(self), string_range) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a line spanning `string_range` starting at horizontal `offset`.
    ///
    /// # Safety
    ///
    /// `string_range` must lie within the backing `CFAttributedString`'s UTF-16 length.
    #[inline]
    pub unsafe fn line_with_offset(
        &self,
        string_range: CFRange,
        offset: c_double,
    ) -> Option<CfRef<CTLine>> {
        // SAFETY: `self` is valid; caller guarantees `string_range` is in bounds.
        let raw =
            unsafe { CTTypesetterCreateLineWithOffset(ptr::from_ref(self), string_range, offset) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Suggests the UTF-16 character count for a line break starting at `start_index`.
    ///
    /// # Safety
    ///
    /// `start_index` must be non-negative and within the backing string's UTF-16 length.
    #[inline]
    pub unsafe fn suggest_line_break(&self, start_index: CFIndex, width: c_double) -> CFIndex {
        // SAFETY: `self` is valid; caller guarantees `start_index` is in bounds.
        unsafe { CTTypesetterSuggestLineBreak(ptr::from_ref(self), start_index, width) }
    }

    /// Suggests a line break starting at `start_index` with starting horizontal `offset`.
    ///
    /// # Safety
    ///
    /// `start_index` must be non-negative and within the backing string's UTF-16 length.
    #[inline]
    pub unsafe fn suggest_line_break_with_offset(
        &self,
        start_index: CFIndex,
        width: c_double,
        offset: c_double,
    ) -> CFIndex {
        // SAFETY: `self` is valid; caller guarantees `start_index` is in bounds.
        unsafe {
            CTTypesetterSuggestLineBreakWithOffset(ptr::from_ref(self), start_index, width, offset)
        }
    }

    /// Suggests the UTF-16 character count for a cluster break starting at `start_index`.
    ///
    /// # Safety
    ///
    /// `start_index` must be non-negative and within the backing string's UTF-16 length.
    #[inline]
    pub unsafe fn suggest_cluster_break(&self, start_index: CFIndex, width: c_double) -> CFIndex {
        // SAFETY: `self` is valid; caller guarantees `start_index` is in bounds.
        unsafe { CTTypesetterSuggestClusterBreak(ptr::from_ref(self), start_index, width) }
    }

    /// Suggests a cluster break starting at `start_index` with starting horizontal `offset`.
    ///
    /// # Safety
    ///
    /// `start_index` must be non-negative and within the backing string's UTF-16 length.
    #[inline]
    pub unsafe fn suggest_cluster_break_with_offset(
        &self,
        start_index: CFIndex,
        width: c_double,
        offset: c_double,
    ) -> CFIndex {
        // SAFETY: `self` is valid; caller guarantees `start_index` is in bounds.
        unsafe {
            CTTypesetterSuggestClusterBreakWithOffset(
                ptr::from_ref(self),
                start_index,
                width,
                offset,
            )
        }
    }
}
