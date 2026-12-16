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
//! - **Variable fonts** (`fvar`, `avar`, `HVAR`, `gvar` with IUP interpolation, `CFF2`
//!   `ItemVariationStore`, `FeatureVariations`, and `GPOS` `VariationIndex` deltas).
//! - **OpenType layout shaping** (`GDEF` v1.0–1.3, `GSUB` types 1–8 with expansion-bomb caps,
//!   `GPOS` types 1–9, [`ShapePlan`], and reusable [`ShapeBuffer`] with RTL mirroring via
//!   `rune-unicode` and cluster preservation).
//! - **Color fonts** (`CPAL` v0/v1 BGRA-to-RGBA palettes and `COLR` v0/v1 layers and paint graphs).
//! - **Tier-0 ASCII/Latin flat fast-path shaper** ([`AsciiCache`] and [`LatinKern`]) backed by
//!   `GPOS` `PairPos` (formats 1 & 2, including `ExtensionPos`) and legacy `kern` format 0.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod be;
mod cff;
mod cmap;
mod color;
mod error;
mod glyf;
mod gvar;
mod hvar;
mod kern;
mod latin;
mod metrics;
mod name;
mod ot;
mod outline;
mod sfnt;
mod var;

pub use be::{F2Dot14, Fixed, GlyphId, Tag, tags};
pub use cff::{Cff, Cff2, MAX_CHARSTRING_OPS, MAX_SUBR_DEPTH};
pub use cmap::{Cmap, CmapRecord, CmapRecordIter, VariationGlyph};
pub use color::{
    Affine2D, ClipBox, ColorLine, ColorStop, Colr, ColrLayer, ColrLayerIter, CompositeMode, Cpal,
    Extend, FOREGROUND_PALETTE_INDEX, MAX_COLR_DEPTH, Paint, PaintRef, PaletteIter, Rgba8,
};
pub use error::FontError;
pub use glyf::{GlyphScratch, MAX_COMPOSITE_COMPONENTS, MAX_COMPOSITE_DEPTH};
pub use gvar::Gvar;
pub use hvar::{DeltaSetIndexMap, Hvar, ItemVariationStore};
pub use kern::{GposKern, Kern};
pub use latin::{AsciiCache, LatinKern, ShapedGlyph};
pub use metrics::{Head, Hhea, Hmtx, Maxp, Os2, Post, Vhea, Vmtx};
pub use name::{Name, NameRecord, NameRecordIter, name_id};
pub use ot::{
    DEFAULT_FEATURES, Direction, FeatureSetting, Gdef, GlyphClass, Gpos, Gsub,
    MAX_GSUB_EXPANSION_BASE, MAX_GSUB_EXPANSION_FACTOR, MAX_NESTING_DEPTH, ShapeBuffer, ShapePlan,
    lookup_flag,
};
pub use outline::{GlyphMetrics, OutlineSink, Rect, outline_glyph, outline_glyph_scaled};
pub use sfnt::{
    FontRef, SFNT_OPENTYPE, SFNT_TRUE, SFNT_TRUETYPE, TTCF_TAG, TableRecord, TableRecordIter,
    face_count,
};
pub use var::{Avar, AxisRecord, Fvar, NamedInstanceRef, normalize_coords};