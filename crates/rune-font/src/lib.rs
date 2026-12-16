//! Zero-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` OpenType/TrueType core:
//!
//! - **SFNT & TTC reader** (`0x00010000`, `OTTO`, `true`, `ttcf` v1/v2) with binary-searched table
//!   directory and strict checked bounds.
//! - **Core metrics & metadata** (`head`, `hhea`, `maxp`, `OS/2` v0–v5, `post`, `hmtx`, and `name`
//!   v0/v1 with UTF-16BE and MacRoman decoding).
//! - **Character-to-glyph mapping** (`cmap` formats 0, 4, 6, 12, and 14 UVS).
//! - **TrueType outline emission** (`loca` + `glyf` simple and composite glyphs, matched-point
//!   anchoring, `USE_MY_METRICS`, and bounded recursion/component caps) via [`OutlineSink`] and
//!   reusable [`GlyphScratch`].
//! - **Variable fonts** (`fvar`, `avar`, `HVAR`, and `gvar` with IUP interpolation and
//!   phantom-point metric deltas).
//! - **Tier-0 ASCII/Latin flat fast-path shaper** ([`AsciiCache`] and [`LatinKern`]) backed by
//!   `GPOS` `PairPos` (formats 1 & 2, including `ExtensionPos`) and legacy `kern` format 0.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod be;
mod cmap;
mod error;
mod glyf;
mod gvar;
mod hvar;
mod kern;
mod latin;
mod metrics;
mod name;
mod outline;
mod sfnt;
mod var;

pub use be::{F2Dot14, Fixed, GlyphId, Tag, tags};
pub use cmap::{Cmap, CmapRecord, CmapRecordIter, VariationGlyph};
pub use error::FontError;
pub use glyf::{
    GlyphScratch, MAX_COMPOSITE_COMPONENTS, MAX_COMPOSITE_DEPTH, outline_glyph,
    outline_glyph_scaled,
};
pub use gvar::Gvar;
pub use hvar::{DeltaSetIndexMap, Hvar, ItemVariationStore};
pub use kern::{GposKern, Kern};
pub use latin::{AsciiCache, LatinKern, ShapedGlyph};
pub use metrics::{Head, Hhea, Hmtx, Maxp, Os2, Post};
pub use name::{Name, NameRecord, NameRecordIter, name_id};
pub use outline::{GlyphMetrics, OutlineSink, Rect};
pub use sfnt::{
    FontRef, SFNT_OPENTYPE, SFNT_TRUE, SFNT_TRUETYPE, TTCF_TAG, TableRecord, TableRecordIter,
    face_count,
};
pub use var::{Avar, AxisRecord, Fvar, NamedInstanceRef, normalize_coords};