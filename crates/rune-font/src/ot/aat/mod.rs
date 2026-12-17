//! Apple Advanced Typography (AAT) layout tables: `morx` (with `feat`), `kerx` (with `ankr`),
//! and `trak`.

pub mod feat;
pub mod kerx;
pub mod morx;
pub(crate) mod state;
pub mod trak;

use crate::be::Tag;

pub use feat::{Feat, FeatureSelector, collect_aat_selectors};
pub use kerx::{Ankr, Kerx};
pub use morx::Morx;
pub use trak::Trak;

/// AAT extended glyph metamorphosis table tag (`morx`).
pub const TAG_MORX: Tag = Tag::new(*b"morx");
/// AAT extended kerning table tag (`kerx`).
pub const TAG_KERX: Tag = Tag::new(*b"kerx");
/// AAT anchor point table tag (`ankr`).
pub const TAG_ANKR: Tag = Tag::new(*b"ankr");
/// AAT tracking table tag (`trak`).
pub const TAG_TRAK: Tag = Tag::new(*b"trak");
/// AAT feature name table tag (`feat`).
pub const TAG_FEAT: Tag = Tag::new(*b"feat");

/// Sentinel glyph ID marking a glyph deleted by an AAT `morx` subtable.
pub const DELETED_GLYPH: u16 = 0xFFFF;
/// Maximum number of `morx` chains visited per shaping call.
pub const MAX_AAT_CHAINS: usize = 64;
/// Maximum number of subtables visited per `morx` chain or `kerx` table.
pub const MAX_AAT_SUBTABLES: usize = 256;
/// Maximum number of entries pushed onto the `morx` Type 2 ligature component stack.
pub const MAX_AAT_LIG_STACK: usize = 16;
/// Maximum number of ligature actions executed in a single `morx` Type 2 transition.
pub const MAX_AAT_LIG_ACTIONS: usize = 64;
/// Base state-machine transition budget added to `len * MAX_AAT_STEPS_FACTOR`.
pub const MAX_AAT_STEPS_BASE: usize = 4096;
/// Per-glyph state-machine transition budget multiplier.
pub const MAX_AAT_STEPS_FACTOR: usize = 64;

/// Computes the step budget for an AAT state-machine pass over `len` glyphs.
#[inline]
pub(crate) const fn step_budget(len: usize) -> usize {
    len.saturating_mul(MAX_AAT_STEPS_FACTOR)
        .saturating_add(MAX_AAT_STEPS_BASE)
}

/// Selects horizontal AAT `morx` / `kerx` versus OpenType `GSUB` / `GPOS`, matching HarfBuzz:
/// `morx` beats `GSUB`, and `kerx` beats `GPOS` unless OpenType substitution (`!use_morx && has_gsub`)
/// is active (HarfBuzz #3008).
#[inline]
pub(crate) const fn select_aat_tables(
    has_morx: bool,
    has_kerx: bool,
    has_gsub: bool,
    has_gpos: bool,
) -> (bool, bool) {
    let use_morx = has_morx;
    let use_kerx = has_kerx && (use_morx || !has_gpos || !has_gsub);
    (use_morx, use_kerx)
}
