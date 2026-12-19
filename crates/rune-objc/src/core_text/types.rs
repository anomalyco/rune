//! Value types, enums, and bitflags for `CoreText`.

#![allow(non_upper_case_globals)]

use crate::cf::CFOptionFlags;

pub use crate::cf::UniChar;
pub use crate::runtime::CGAffineTransform;

/// Glyph identifier (`CGGlyph`, identical to `core_graphics::CGGlyph`).
pub type CGGlyph = u16;

/// Four-character SFNT font table tag (`CTFontTableTag`, `FourCharCode`).
pub type CTFontTableTag = u32;

/// TrueType glyph outline table tag (`glyf`).
pub const kCTFontTableGlyf: CTFontTableTag = u32::from_be_bytes(*b"glyf");
/// Compact Font Format v1 outline table tag (`CFF `).
pub const kCTFontTableCFF: CTFontTableTag = u32::from_be_bytes(*b"CFF ");
/// Compact Font Format v2 outline table tag (`CFF2`).
pub const kCTFontTableCFF2: CTFontTableTag = u32::from_be_bytes(*b"CFF2");
/// Apple hierarchical variable glyph outline table tag (`hvgl`).
pub const kCTFontTableHvgl: CTFontTableTag = u32::from_be_bytes(*b"hvgl");

/// Returns `true` when `tag` is a supported SFNT outline table on Apple targets
/// (`glyf`, `CFF `, `CFF2`, or `hvgl`).
#[inline]
pub const fn is_supported_outline_table_tag(tag: CTFontTableTag) -> bool {
    matches!(
        tag,
        kCTFontTableGlyf | kCTFontTableCFF | kCTFontTableCFF2 | kCTFontTableHvgl
    )
}

/// Returns `true` when `tags` contains at least one supported SFNT outline table on Apple targets
/// (`glyf`, `CFF `, `CFF2`, or `hvgl`).
#[inline]
pub fn has_supported_outline_tags(tags: impl IntoIterator<Item = CTFontTableTag>) -> bool {
    tags.into_iter().any(is_supported_outline_table_tag)
}

/// Returns `true` when `tags` contains standard SFNT outline tables (`glyf`, `CFF `, or `CFF2`)
/// without `hvgl`, proving a font cannot match an `hvgl`-only face.
#[inline]
pub fn has_non_hvgl_outline_tags(tags: impl IntoIterator<Item = CTFontTableTag>) -> bool {
    let mut has_hvgl = false;
    let mut has_other = false;
    for tag in tags {
        if tag == kCTFontTableHvgl {
            has_hvgl = true;
        } else if is_supported_outline_table_tag(tag) {
            has_other = true;
        }
    }
    has_other && !has_hvgl
}

define_bitflags! {
    /// Options accepted by `CTFontCopyAvailableTables` (`CTFontTableOptions`).
    pub struct CTFontTableOptions(u32) {
        const NoOptions = 0;
        const ExcludeSynthetic = 1 << 0;
    }
}

/// Bit shift of the stylistic class field inside [`CTFontSymbolicTraits`].
pub const kCTFontClassMaskShift: u32 = 28;

define_bitflags! {
    /// Symbolic traits bitfield describing a font face (`CTFontSymbolicTraits`).
    pub struct CTFontSymbolicTraits(u32) {
        const TraitItalic = 1 << 0;
        const TraitBold = 1 << 1;
        const TraitExpanded = 1 << 5;
        const TraitCondensed = 1 << 6;
        const TraitMonoSpace = 1 << 10;
        const TraitVertical = 1 << 11;
        const TraitUIOptimized = 1 << 12;
        const TraitColorGlyphs = 1 << 13;
        const TraitComposite = 1 << 14;
        const TraitClassMask = 15 << kCTFontClassMaskShift;
        const ItalicTrait = 1 << 0;
        const BoldTrait = 1 << 1;
        const ExpandedTrait = 1 << 5;
        const CondensedTrait = 1 << 6;
        const MonoSpaceTrait = 1 << 10;
        const VerticalTrait = 1 << 11;
        const UIOptimizedTrait = 1 << 12;
        const ColorGlyphsTrait = 1 << 13;
        const CompositeTrait = 1 << 14;
        const ClassMaskTrait = 15 << kCTFontClassMaskShift;
    }
}

define_bitflags! {
    /// Stylistic class bits stored in the upper nibble of [`CTFontSymbolicTraits`].
    pub struct CTFontStylisticClass(u32) {
        const ClassUnknown = 0 << kCTFontClassMaskShift;
        const ClassOldStyleSerifs = 1 << kCTFontClassMaskShift;
        const ClassTransitionalSerifs = 2 << kCTFontClassMaskShift;
        const ClassModernSerifs = 3 << kCTFontClassMaskShift;
        const ClassClarendonSerifs = 4 << kCTFontClassMaskShift;
        const ClassSlabSerifs = 5 << kCTFontClassMaskShift;
        const ClassFreeformSerifs = 7 << kCTFontClassMaskShift;
        const ClassSansSerif = 8 << kCTFontClassMaskShift;
        const ClassOrnamentals = 9 << kCTFontClassMaskShift;
        const ClassScripts = 10 << kCTFontClassMaskShift;
        const ClassSymbolic = 12 << kCTFontClassMaskShift;
    }
}

define_enum! {
    /// Glyph orientation passed to metrics queries (`CTFontOrientation`).
    pub struct CTFontOrientation(u32) {
        const Default = 0;
        const Horizontal = 1;
        const Vertical = 2;
    }
}

define_enum! {
    /// System UI font role passed to `CTFontCreateUIFontForLanguage` (`CTFontUIFontType`).
    pub struct CTFontUIFontType(u32) {
        const None = u32::MAX;
        const User = 0;
        const UserFixedPitch = 1;
        const System = 2;
        const EmphasizedSystem = 3;
        const SmallSystem = 4;
        const SmallEmphasizedSystem = 5;
        const MiniSystem = 6;
        const MiniEmphasizedSystem = 7;
        const Views = 8;
        const Application = 9;
        const Label = 10;
        const MenuTitle = 11;
        const MenuItem = 12;
        const MenuItemMark = 13;
        const MenuItemCmdKey = 14;
        const WindowTitle = 15;
        const PushButton = 16;
        const UtilityWindowTitle = 17;
        const AlertHeader = 18;
        const SystemDetail = 19;
        const EmphasizedSystemDetail = 20;
        const Toolbar = 21;
        const SmallToolbar = 22;
        const Message = 23;
        const Palette = 24;
        const ToolTip = 25;
        const ControlContent = 26;
    }
}

define_bitflags! {
    /// Options accepted by `CTFont` creation APIs (`CTFontOptions`).
    pub struct CTFontOptions(CFOptionFlags) {
        const Default = 0;
        const PreventAutoActivation = 1 << 0;
        const PreventAutoDownload = 1 << 1;
        const PreferSystemFont = 1 << 2;
    }
}

define_enum! {
    /// Registration scope for `CTFontManager` (`CTFontManagerScope`).
    pub struct CTFontManagerScope(u32) {
        const None = 0;
        const Process = 1;
        const Persistent = 2;
        const Session = 3;
        const User = 2;
    }
}

define_bitflags! {
    /// Status flags returned by `CTRunGetStatus` (`CTRunStatus`).
    pub struct CTRunStatus(u32) {
        const NoStatus = 0;
        const RightToLeft = 1 << 0;
        const NonMonotonic = 1 << 1;
        const HasNonIdentityMatrix = 1 << 2;
    }
}

define_bitflags! {
    /// Bounds options passed to `CTLineGetBoundsWithOptions` (`CTLineBoundsOptions`).
    pub struct CTLineBoundsOptions(CFOptionFlags) {
        const ExcludeTypographicLeading = 1 << 0;
        const ExcludeTypographicShifts = 1 << 1;
        const UseHangingPunctuation = 1 << 2;
        const UseGlyphPathBounds = 1 << 3;
        const UseOpticalBounds = 1 << 4;
        const IncludeLanguageExtents = 1 << 5;
    }
}
