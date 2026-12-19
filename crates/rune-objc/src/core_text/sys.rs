//! Raw `CoreText` opaque types, reference aliases, constants, and foreign
//! declarations.

#![allow(non_upper_case_globals)]

use core::ffi::{c_double, c_uint};

use crate::cf::{
    CFArrayRef, CFAttributedStringRef, CFDataRef, CFDictionaryRef, CFErrorRef, CFIndex, CFRange,
    CFSetRef, CFStringRef, CFTypeID, CFTypeRef, CFURLRef, UniChar,
};
#[cfg(feature = "core-graphics")]
use crate::core_graphics::{CGContextRef, CGFontRef, CGPathRef};
use crate::runtime::{CGAffineTransform, CGFloat, CGPoint, CGRect, CGSize};

use super::types::{
    CGGlyph, CTFontManagerScope, CTFontOrientation, CTFontSymbolicTraits, CTFontTableOptions,
    CTFontUIFontType, CTLineBoundsOptions, CTRunStatus,
};

define_cf_type! {
    /// Opaque `CTFont` CoreFoundation-bridged object.
    pub struct CTFont;
}
define_cf_type! {
    /// Opaque `CTFontDescriptor` CoreFoundation-bridged object.
    pub struct CTFontDescriptor;
}
define_cf_type! {
    /// Opaque `CTFontCollection` CoreFoundation-bridged object.
    pub struct CTFontCollection;
}
define_cf_type! {
    /// Opaque `CTLine` CoreFoundation-bridged object.
    pub struct CTLine;
}
define_cf_type! {
    /// Opaque `CTRun` CoreFoundation-bridged object.
    pub struct CTRun;
}
define_cf_type! {
    /// Opaque `CTTypesetter` CoreFoundation-bridged object.
    pub struct CTTypesetter;
}

/// Raw `CTFontRef`.
pub type CTFontRef = *const CTFont;
/// Raw `CTFontDescriptorRef`.
pub type CTFontDescriptorRef = *const CTFontDescriptor;
/// Raw `CTFontCollectionRef`.
pub type CTFontCollectionRef = *const CTFontCollection;
/// Raw `CTLineRef`.
pub type CTLineRef = *const CTLine;
/// Raw `CTRunRef`.
pub type CTRunRef = *const CTRun;
/// Raw `CTTypesetterRef`.
pub type CTTypesetterRef = *const CTTypesetter;

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    pub static kCTFontURLAttribute: CFStringRef;
    pub static kCTFontNameAttribute: CFStringRef;
    pub static kCTFontDisplayNameAttribute: CFStringRef;
    pub static kCTFontFamilyNameAttribute: CFStringRef;
    pub static kCTFontStyleNameAttribute: CFStringRef;
    pub static kCTFontTraitsAttribute: CFStringRef;
    pub static kCTFontVariationAttribute: CFStringRef;
    pub static kCTFontVariationAxesAttribute: CFStringRef;
    pub static kCTFontSizeAttribute: CFStringRef;
    pub static kCTFontMatrixAttribute: CFStringRef;
    pub static kCTFontCascadeListAttribute: CFStringRef;
    pub static kCTFontLanguagesAttribute: CFStringRef;

    pub static kCTFontSymbolicTrait: CFStringRef;
    pub static kCTFontWeightTrait: CFStringRef;
    pub static kCTFontWidthTrait: CFStringRef;
    pub static kCTFontSlantTrait: CFStringRef;

    pub static kCTFontVariationAxisIdentifierKey: CFStringRef;
    pub static kCTFontVariationAxisMinimumValueKey: CFStringRef;
    pub static kCTFontVariationAxisMaximumValueKey: CFStringRef;
    pub static kCTFontVariationAxisDefaultValueKey: CFStringRef;
    pub static kCTFontVariationAxisNameKey: CFStringRef;
    pub static kCTFontVariationAxisHiddenKey: CFStringRef;

    pub static kCTFontCollectionRemoveDuplicatesOption: CFStringRef;

    pub static kCTFontAttributeName: CFStringRef;
    pub static kCTForegroundColorAttributeName: CFStringRef;
    pub static kCTForegroundColorFromContextAttributeName: CFStringRef;
    pub static kCTKernAttributeName: CFStringRef;
    pub static kCTLigatureAttributeName: CFStringRef;
    pub static kCTLanguageAttributeName: CFStringRef;
    pub static kCTUnderlineStyleAttributeName: CFStringRef;
    pub static kCTUnderlineColorAttributeName: CFStringRef;
    pub static kCTSuperscriptAttributeName: CFStringRef;
    pub static kCTStrokeWidthAttributeName: CFStringRef;
    pub static kCTStrokeColorAttributeName: CFStringRef;
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C-unwind" {
    pub fn CTFontGetTypeID() -> CFTypeID;
    pub fn CTFontCreateWithName(
        name: CFStringRef,
        size: CGFloat,
        matrix: *const CGAffineTransform,
    ) -> CTFontRef;
    pub fn CTFontCreateWithFontDescriptor(
        descriptor: CTFontDescriptorRef,
        size: CGFloat,
        matrix: *const CGAffineTransform,
    ) -> CTFontRef;
    pub fn CTFontCreateUIFontForLanguage(
        ui_type: CTFontUIFontType,
        size: CGFloat,
        language: CFStringRef,
    ) -> CTFontRef;
    pub fn CTFontCreateCopyWithAttributes(
        font: CTFontRef,
        size: CGFloat,
        matrix: *const CGAffineTransform,
        attributes: CTFontDescriptorRef,
    ) -> CTFontRef;
    pub fn CTFontCreateCopyWithSymbolicTraits(
        font: CTFontRef,
        size: CGFloat,
        matrix: *const CGAffineTransform,
        sym_trait_value: CTFontSymbolicTraits,
        sym_trait_mask: CTFontSymbolicTraits,
    ) -> CTFontRef;
    pub fn CTFontCreateCopyWithFamily(
        font: CTFontRef,
        size: CGFloat,
        matrix: *const CGAffineTransform,
        family: CFStringRef,
    ) -> CTFontRef;
    pub fn CTFontCreateForString(
        current_font: CTFontRef,
        string: CFStringRef,
        range: CFRange,
    ) -> CTFontRef;
    pub fn CTFontCreateForStringWithLanguage(
        current_font: CTFontRef,
        string: CFStringRef,
        range: CFRange,
        language: CFStringRef,
    ) -> CTFontRef;
    pub fn CTFontCopyFontDescriptor(font: CTFontRef) -> CTFontDescriptorRef;
    pub fn CTFontCopyAttribute(font: CTFontRef, attribute: CFStringRef) -> CFTypeRef;
    pub fn CTFontGetSize(font: CTFontRef) -> CGFloat;
    pub fn CTFontGetMatrix(font: CTFontRef) -> CGAffineTransform;
    pub fn CTFontGetSymbolicTraits(font: CTFontRef) -> CTFontSymbolicTraits;
    pub fn CTFontCopyTraits(font: CTFontRef) -> CFDictionaryRef;
    pub fn CTFontCopyDefaultCascadeListForLanguages(
        font: CTFontRef,
        language_pref_list: CFArrayRef,
    ) -> CFArrayRef;
    pub fn CTFontCopyPostScriptName(font: CTFontRef) -> CFStringRef;
    pub fn CTFontCopyFamilyName(font: CTFontRef) -> CFStringRef;
    pub fn CTFontCopyFullName(font: CTFontRef) -> CFStringRef;
    pub fn CTFontCopyDisplayName(font: CTFontRef) -> CFStringRef;
    pub fn CTFontCopyVariationAxes(font: CTFontRef) -> CFArrayRef;
    pub fn CTFontCopyAvailableTables(font: CTFontRef, options: CTFontTableOptions) -> CFArrayRef;
    pub fn CTFontGetGlyphsForCharacters(
        font: CTFontRef,
        characters: *const UniChar,
        glyphs: *mut CGGlyph,
        count: CFIndex,
    ) -> bool;
    pub fn CTFontGetAscent(font: CTFontRef) -> CGFloat;
    pub fn CTFontGetDescent(font: CTFontRef) -> CGFloat;
    pub fn CTFontGetLeading(font: CTFontRef) -> CGFloat;
    pub fn CTFontGetUnitsPerEm(font: CTFontRef) -> c_uint;
    pub fn CTFontGetGlyphCount(font: CTFontRef) -> CFIndex;
    pub fn CTFontGetBoundingBox(font: CTFontRef) -> CGRect;
    pub fn CTFontGetUnderlinePosition(font: CTFontRef) -> CGFloat;
    pub fn CTFontGetUnderlineThickness(font: CTFontRef) -> CGFloat;
    pub fn CTFontGetSlantAngle(font: CTFontRef) -> CGFloat;
    pub fn CTFontGetCapHeight(font: CTFontRef) -> CGFloat;
    pub fn CTFontGetXHeight(font: CTFontRef) -> CGFloat;
    pub fn CTFontGetBoundingRectsForGlyphs(
        font: CTFontRef,
        orientation: CTFontOrientation,
        glyphs: *const CGGlyph,
        bounding_rects: *mut CGRect,
        count: CFIndex,
    ) -> CGRect;
    pub fn CTFontGetAdvancesForGlyphs(
        font: CTFontRef,
        orientation: CTFontOrientation,
        glyphs: *const CGGlyph,
        advances: *mut CGSize,
        count: CFIndex,
    ) -> c_double;
    #[cfg(feature = "core-graphics")]
    pub fn CTFontCopyGraphicsFont(
        font: CTFontRef,
        attributes: *mut CTFontDescriptorRef,
    ) -> CGFontRef;
    #[cfg(feature = "core-graphics")]
    pub fn CTFontCreatePathForGlyph(
        font: CTFontRef,
        glyph: CGGlyph,
        matrix: *const CGAffineTransform,
    ) -> CGPathRef;
    #[cfg(feature = "core-graphics")]
    pub fn CTFontDrawGlyphs(
        font: CTFontRef,
        glyphs: *const CGGlyph,
        positions: *const CGPoint,
        count: usize,
        context: CGContextRef,
    );

    pub fn CTFontDescriptorGetTypeID() -> CFTypeID;
    pub fn CTFontDescriptorCreateWithNameAndSize(
        name: CFStringRef,
        size: CGFloat,
    ) -> CTFontDescriptorRef;
    pub fn CTFontDescriptorCreateWithAttributes(attributes: CFDictionaryRef)
    -> CTFontDescriptorRef;
    pub fn CTFontDescriptorCreateCopyWithAttributes(
        original: CTFontDescriptorRef,
        attributes: CFDictionaryRef,
    ) -> CTFontDescriptorRef;
    pub fn CTFontDescriptorCopyAttributes(descriptor: CTFontDescriptorRef) -> CFDictionaryRef;
    pub fn CTFontDescriptorCopyAttribute(
        descriptor: CTFontDescriptorRef,
        attribute: CFStringRef,
    ) -> CFTypeRef;
    pub fn CTFontDescriptorCreateMatchingFontDescriptors(
        descriptor: CTFontDescriptorRef,
        mandatory_attributes: CFSetRef,
    ) -> CFArrayRef;
    pub fn CTFontDescriptorCreateMatchingFontDescriptor(
        descriptor: CTFontDescriptorRef,
        mandatory_attributes: CFSetRef,
    ) -> CTFontDescriptorRef;

    pub fn CTFontCollectionGetTypeID() -> CFTypeID;
    pub fn CTFontCollectionCreateFromAvailableFonts(
        options: CFDictionaryRef,
    ) -> CTFontCollectionRef;
    pub fn CTFontCollectionCreateWithFontDescriptors(
        query_descriptors: CFArrayRef,
        options: CFDictionaryRef,
    ) -> CTFontCollectionRef;
    pub fn CTFontCollectionCreateMatchingFontDescriptors(
        collection: CTFontCollectionRef,
    ) -> CFArrayRef;

    pub fn CTFontManagerCopyAvailablePostScriptNames() -> CFArrayRef;
    pub fn CTFontManagerCopyAvailableFontFamilyNames() -> CFArrayRef;
    pub fn CTFontManagerCreateFontDescriptorsFromURL(file_url: CFURLRef) -> CFArrayRef;
    pub fn CTFontManagerCreateFontDescriptorsFromData(data: CFDataRef) -> CFArrayRef;
    pub fn CTFontManagerRegisterFontsForURL(
        font_url: CFURLRef,
        scope: CTFontManagerScope,
        error: *mut CFErrorRef,
    ) -> bool;
    pub fn CTFontManagerUnregisterFontsForURL(
        font_url: CFURLRef,
        scope: CTFontManagerScope,
        error: *mut CFErrorRef,
    ) -> bool;
    #[cfg(feature = "core-graphics")]
    pub fn CTFontManagerRegisterGraphicsFont(font: CGFontRef, error: *mut CFErrorRef) -> bool;
    #[cfg(feature = "core-graphics")]
    pub fn CTFontManagerUnregisterGraphicsFont(font: CGFontRef, error: *mut CFErrorRef) -> bool;

    pub fn CTLineGetTypeID() -> CFTypeID;
    pub fn CTLineCreateWithAttributedString(attr_string: CFAttributedStringRef) -> CTLineRef;
    pub fn CTLineGetGlyphCount(line: CTLineRef) -> CFIndex;
    pub fn CTLineGetGlyphRuns(line: CTLineRef) -> CFArrayRef;
    pub fn CTLineGetStringRange(line: CTLineRef) -> CFRange;
    pub fn CTLineGetPenOffsetForFlush(
        line: CTLineRef,
        flush_factor: CGFloat,
        flush_width: c_double,
    ) -> c_double;
    pub fn CTLineGetTypographicBounds(
        line: CTLineRef,
        ascent: *mut CGFloat,
        descent: *mut CGFloat,
        leading: *mut CGFloat,
    ) -> c_double;
    pub fn CTLineGetBoundsWithOptions(line: CTLineRef, options: CTLineBoundsOptions) -> CGRect;
    pub fn CTLineGetStringIndexForPosition(line: CTLineRef, position: CGPoint) -> CFIndex;
    pub fn CTLineGetOffsetForStringIndex(
        line: CTLineRef,
        char_index: CFIndex,
        secondary_offset: *mut CGFloat,
    ) -> CGFloat;
    #[cfg(feature = "core-graphics")]
    pub fn CTLineDraw(line: CTLineRef, context: CGContextRef);

    pub fn CTRunGetTypeID() -> CFTypeID;
    pub fn CTRunGetGlyphCount(run: CTRunRef) -> CFIndex;
    pub fn CTRunGetAttributes(run: CTRunRef) -> CFDictionaryRef;
    pub fn CTRunGetStatus(run: CTRunRef) -> CTRunStatus;
    pub fn CTRunGetGlyphsPtr(run: CTRunRef) -> *const CGGlyph;
    pub fn CTRunGetGlyphs(run: CTRunRef, range: CFRange, buffer: *mut CGGlyph);
    pub fn CTRunGetPositionsPtr(run: CTRunRef) -> *const CGPoint;
    pub fn CTRunGetPositions(run: CTRunRef, range: CFRange, buffer: *mut CGPoint);
    pub fn CTRunGetAdvancesPtr(run: CTRunRef) -> *const CGSize;
    pub fn CTRunGetAdvances(run: CTRunRef, range: CFRange, buffer: *mut CGSize);
    pub fn CTRunGetStringIndicesPtr(run: CTRunRef) -> *const CFIndex;
    pub fn CTRunGetStringIndices(run: CTRunRef, range: CFRange, buffer: *mut CFIndex);
    pub fn CTRunGetStringRange(run: CTRunRef) -> CFRange;
    pub fn CTRunGetTypographicBounds(
        run: CTRunRef,
        range: CFRange,
        ascent: *mut CGFloat,
        descent: *mut CGFloat,
        leading: *mut CGFloat,
    ) -> c_double;
    pub fn CTRunGetTextMatrix(run: CTRunRef) -> CGAffineTransform;
    #[cfg(feature = "core-graphics")]
    pub fn CTRunDraw(run: CTRunRef, context: CGContextRef, range: CFRange);

    pub fn CTTypesetterGetTypeID() -> CFTypeID;
    pub fn CTTypesetterCreateWithAttributedString(string: CFAttributedStringRef)
    -> CTTypesetterRef;
    pub fn CTTypesetterCreateWithAttributedStringAndOptions(
        string: CFAttributedStringRef,
        options: CFDictionaryRef,
    ) -> CTTypesetterRef;
    pub fn CTTypesetterCreateLine(typesetter: CTTypesetterRef, string_range: CFRange) -> CTLineRef;
    pub fn CTTypesetterCreateLineWithOffset(
        typesetter: CTTypesetterRef,
        string_range: CFRange,
        offset: c_double,
    ) -> CTLineRef;
    pub fn CTTypesetterSuggestLineBreak(
        typesetter: CTTypesetterRef,
        start_index: CFIndex,
        width: c_double,
    ) -> CFIndex;
    pub fn CTTypesetterSuggestLineBreakWithOffset(
        typesetter: CTTypesetterRef,
        start_index: CFIndex,
        width: c_double,
        offset: c_double,
    ) -> CFIndex;
    pub fn CTTypesetterSuggestClusterBreak(
        typesetter: CTTypesetterRef,
        start_index: CFIndex,
        width: c_double,
    ) -> CFIndex;
    pub fn CTTypesetterSuggestClusterBreakWithOffset(
        typesetter: CTTypesetterRef,
        start_index: CFIndex,
        width: c_double,
        offset: c_double,
    ) -> CFIndex;
}
