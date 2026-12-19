//! Zero-external-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` OpenType/TrueType
//! core (depending only on workspace crate `rune-unicode`):
//!
//! - **SFNT & TTC reader** (`0x00010000`, `OTTO`, `true`, `ttcf` v1/v2) with binary-searched table
//!   directory and strict checked bounds.
//! - **Core metrics & metadata** (`head`, `hhea`, `vhea`, `maxp`, `OS/2` v0–v5, `post`, `hmtx`,
//!   `vmtx`, and `name` v0/v1 with UTF-16BE and MacRoman decoding).
//! - **Character-to-glyph mapping** (`cmap` formats 0, 4, 6, 12, and 14 UVS).
//! - **TrueType & CFF/CFF2 outline emission** (`loca`/`glyf` simple and composite glyphs, plus
//!   `CFF ` v1 including CID `FDArray`/`FDSelect` and variable `CFF2` `vsindex`/`blend` Type 2
//!   CharStrings with bounded subroutine depth and operator caps) via [`OutlineSink`] and reusable
//!   [`GlyphScratch`].
//! - **Variable fonts & style metadata** (`fvar`, `avar`, `HVAR`, `VVAR`, `MVAR`, `STAT` v1.0–1.2,
//!   `gvar` with IUP interpolation, `CFF2` `ItemVariationStore`, `FeatureVariations`, and `GPOS`
//!   `VariationIndex` deltas).
//! - **OpenType layout & complex-script shaping** (`GDEF` v1.0–1.3, `GSUB` types 1–8 with
//!   expansion-bomb caps, `GPOS` types 1–9, per-glyph feature masks on [`ShapeBuffer`], automatic
//!   Arabic/Syriac joining, Hebrew mark ordering, Hangul Jamo composition/decomposition, Indic,
//!   Thai/Lao, Khmer, Myanmar, Tibetan, and Universal Shaping Engine (USE) shaping via
//!   [`ComplexShaper`], plus [`ShapePlan`] and
//!   RTL mirroring).
//! - **Color, bitmap & `SVG ` glyphs** (`CPAL` v0/v1, `COLR` v0/v1 paint graphs, `sbix` strikes
//!   with bounded `'dupe'` resolution, `CBLC`/`CBDT` and `EBLC`/`EBDT` index formats 1–5 and image
//!   formats 1/2/5/6/7/17/18/19, and `SVG ` document slices with gzip detection).
//! - **Tier-0 ASCII/Latin flat fast-path shaper** ([`AsciiCache`] and [`LatinKern`]) backed by
//!   `GPOS` `PairPos` (formats 1 & 2, including `ExtensionPos`) and legacy `kern` format 0.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod audit;
mod be;
mod bitmap;
mod cff;
mod cmap;
mod color;
mod error;
mod glyf;
mod gvar;
pub mod hint;
mod hvar;
mod kern;
mod latin;
mod metrics;
mod name;
mod ot;
mod outline;
mod sfnt;
mod var;
mod var_meta;

pub use be::{F2Dot14, Fixed, GlyphId, Tag, tags};
pub use bitmap::{
    BitmapData, BitmapDataFormat, BitmapFormat, BitmapGlyph, BitmapMetrics, BitmapOrigin,
    BitmapStrike, EmbeddedBitmaps, MAX_SBIX_DUPE_DEPTH, MaskData, Sbix, SbixGlyph, SbixStrike,
    SelectedBitmap, Svg, SvgDocument, sbix_type, select_bitmap_glyph,
};
pub use cff::{Cff, Cff2, MAX_CHARSTRING_OPS, MAX_SUBR_DEPTH};
pub use cmap::{Cmap, CmapRecord, CmapRecordIter, PrimaryEncoding, VariationGlyph};
pub use color::{
    Affine2D, Brush, ClipBox, ColorLine, ColorPainter, ColorStop, Colr, ColrLayer, ColrLayerIter,
    CompositeMode, Cpal, Extend, FOREGROUND_PALETTE_INDEX, MAX_COLR_DEPTH, MAX_COLR_NODES, Paint,
    PaintRef, PaletteIter, Point2D, Rgba8,
};
pub use error::FontError;
pub use glyf::{GlyphScratch, MAX_COMPOSITE_COMPONENTS, MAX_COMPOSITE_DEPTH};
pub use gvar::Gvar;
pub use hint::{
    AutoHintMetrics, BlueZone, F26Dot6, Gasp, GaspRange, HintError, HintInstance, HintLimits,
    HintMode, HintProgram, MAX_BLUE_ZONES, Point26, PointI32, RoundMode, RoundState,
    autohint_points, gasp_behavior, gasp_flags, has_hinting, outline_glyph_hinted,
};
pub use hvar::{DeltaSetIndexMap, Hvar, ItemVariationStore};
pub use kern::{GposKern, Kern};
pub use latin::{AsciiCache, LatinKern, ShapedGlyph};
pub use metrics::{Decoration, Head, Hhea, Hmtx, Maxp, Os2, Post, ScaledMetrics, Vhea, Vmtx};
pub use name::{
    LocalizedChars, LocalizedString, LocalizedStrings, Name, NameRecord, NameRecordIter, name_id,
};
pub use ot::{
    BufferClusterLevel, ComplexShaper, DEFAULT_FEATURES, Direction, Feature, FeatureSetting, Gdef,
    GlyphBuffer, GlyphClass, GlyphInfo, GlyphPosition, Gpos, Gsub, IndicCategory, IndicScript,
    JOINING_TABLE_BYTES, JoiningType, LangTags, Language, LanguageParseError,
    MAX_CONTEXT_CODEPOINTS, MAX_GSUB_EXPANSION_BASE, MAX_GSUB_EXPANSION_FACTOR, MAX_LOOKUP_OPS,
    MAX_NESTING_DEPTH, MAX_SYLLABLE_LEN, ShapeBuffer, ShapeOptions, ShapePlan, Shaper,
    ShaperBuilder, ShaperData, ShaperInstance, USE_TABLE_BYTES, UnicodeBuffer, UseCategory,
    Variation, compose_syllable, compute_joining_masks, decompose_syllable, glyph_mask,
    guess_script_direction, hebrew_combining_class, indic_category, is_default_ignorable,
    is_hangul_syllable, joining_type, lookup_flag, thai_combining_class, tibetan_combining_class,
    use_category,
};
#[cfg(feature = "aat")]
pub use ot::aat;
pub use outline::{GlyphMetrics, OutlineSink, Rect, outline_glyph, outline_glyph_scaled};
pub use sfnt::{
    FontRef, SFNT_OPENTYPE, SFNT_TRUE, SFNT_TRUETYPE, TTCF_TAG, TableRecord, TableRecordIter,
    face_count,
};
pub use var::{
    Avar, AxisRecord, Fvar, NamedInstanceRef, normalize_coords, normalize_coords_into_slice,
};
pub use var_meta::{
    AxisValue, AxisValuePair, AxisValuePairs, DesignAxisRecord, Mvar, Stat, Vvar, axis_value_flags,
};
