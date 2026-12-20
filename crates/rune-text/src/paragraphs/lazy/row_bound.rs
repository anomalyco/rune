//! Pass-local per-byte font-unit upper-bound table for skipping ASCII rows that cannot raise a
//! waiting run's current maximum width.

#![forbid(unsafe_code)]

#[cfg(test)]
use std::cell::Cell;

use crate::engine::ascii_table::{AsciiShapeTable, UNBOUNDED_ADVANCE};

use super::ascii::{AsciiLine, AsciiShapePlan};

/// Minimum scanned byte range required before building the pass-local row upper-bound table.
pub(in crate::paragraphs) const ROW_BOUND_MIN_SCAN_BYTES: usize = 1024 * 1024;
/// Maximum byte length of a single row checked against the pass-local upper-bound table so
/// cumulative `f32` rounding across at most 256 positive glyph advances stays well below
/// `1.0 - ROW_BOUND_MARGIN`.
pub(in crate::paragraphs) const ROW_BOUND_MAX_BYTES: usize = 256;
/// Minimum inclusive `AsciiShapePlan::px_scale` (`font_size / upem`) accepted by the table.
pub(in crate::paragraphs) const ROW_BOUND_MIN_SCALE: f32 = 1e-8;
/// Maximum inclusive `AsciiShapePlan::px_scale` (`font_size / upem`) accepted by the table.
pub(in crate::paragraphs) const ROW_BOUND_MAX_SCALE: f32 = 1e4;
/// Multiplicative `f64` headroom factor applied to the current run maximum: at most 256 positive
/// advances suffer at most 258 `f32` roundings (`(1 + 2^-24)^258 - 1 < 1.6e-5`), and fallback
/// `next_up()` adds at most `2^-23`, keeping the bounded pixel sum strictly below the current max.
pub(in crate::paragraphs) const ROW_BOUND_MARGIN: f64 = 0.9996;
/// Consecutive misses after which the table disables itself for the remainder of the scan.
pub(in crate::paragraphs) const ROW_BOUND_MAX_MISSES: u8 = 24;
/// Sentinel stored in [`AsciiRowBound::upper`] for any byte outside `0x20..0x7f` or any byte
/// lacking a verified finite non-negative font-unit upper bound.
pub(in crate::paragraphs) const UNSUPPORTED_BOUND: u32 = u32::MAX;

#[cfg(test)]
thread_local! {
    static ROW_BOUND_BUILDS: Cell<usize> = const { Cell::new(0) };
    static ROW_BOUND_HITS: Cell<usize> = const { Cell::new(0) };
    static ROW_BOUND_MISSES: Cell<usize> = const { Cell::new(0) };
    static ROW_BOUND_DISABLED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_row_bound_builds() -> usize {
    ROW_BOUND_BUILDS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_row_bound_hits() -> usize {
    ROW_BOUND_HITS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_row_bound_misses() -> usize {
    ROW_BOUND_MISSES.with(|c| c.replace(0))
}

#[cfg(test)]
pub(in crate::paragraphs) fn with_row_bound_disabled<R>(f: impl FnOnce() -> R) -> R {
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            ROW_BOUND_DISABLED.with(|c| c.set(self.0));
        }
    }
    let prev = ROW_BOUND_DISABLED.with(|c| c.replace(true));
    let _guard = Guard(prev);
    f()
}

/// Builds a 256-entry font-unit upper-bound table covering both the direct/cached pair reader
/// (including the unkerned final byte) and `AsciiLine::fallback_one_line_width`.
///
/// Bytes outside `0x20..0x7f` and bytes whose fallback `max_x_advance` is negative or
/// [`UNBOUNDED_ADVANCE`] remain [`UNSUPPORTED_BOUND`] so any row containing them falls back to the
/// ordinary reader. Returns `None` if `max_x_advance` is unavailable, any printable base or pair
/// advance is non-positive or overflows `i32`, or no byte is bounded.
fn build_upper_table(plan: &AsciiShapePlan) -> Option<[u32; 256]> {
    let table: &AsciiShapeTable = &plan.table;
    let fb_max = plan.max_x_advance()?;
    let mut upper = [UNSUPPORTED_BOUND; 256];
    let mut any = false;
    for (s1, &fb) in fb_max.iter().enumerate() {
        let b1 = 0x20 + s1 as u8;
        let base = table.base_x_advance(b1);
        if base <= 0 {
            return None;
        }
        let mut pair_max = base;
        let (rights, deltas) = table.kern_row(s1);
        for (&r, &d) in rights.iter().zip(deltas) {
            if (0x20..0x7f).contains(&r) {
                let sum = base.checked_add(d)?;
                if sum <= 0 {
                    return None;
                }
                if sum > pair_max {
                    pair_max = sum;
                }
            }
        }
        if fb < 0 || fb == UNBOUNDED_ADVANCE {
            continue;
        }
        let entry = u32::try_from(pair_max.max(fb)).ok()?;
        if entry == UNSUPPORTED_BOUND {
            return None;
        }
        upper[usize::from(b1)] = entry;
        any = true;
    }
    any.then_some(upper)
}

/// Pass-local 256-entry upper-bound table (in integer font units) for a single certified positive
/// kerned ASCII shaping plan with zero letter and word spacing.
pub(in crate::paragraphs) struct AsciiRowBound {
    upper: [u32; 256],
    px_scale: f64,
    misses: u8,
}

impl AsciiRowBound {
    /// Builds the pass-local upper-bound table when `ascii` carries a certified positive kerned
    /// plan with zero letter/word spacing, `px_scale` in `1e-8..=1e4`, and a finite positive
    /// `max_width`.
    pub(in crate::paragraphs) fn from_ascii(
        ascii: &AsciiLine,
        max_width: Option<f32>,
    ) -> Option<Self> {
        #[cfg(test)]
        if ROW_BOUND_DISABLED.with(Cell::get) {
            return None;
        }
        if !ascii.all_positive
            || ascii.has_letter_spacing
            || !max_width.is_some_and(|w| w.is_finite() && w > 0.0)
        {
            return None;
        }
        Self::from_plan(ascii.shape_plan.as_ref()?)
    }

    /// Builds the pass-local upper-bound table directly from a verified [`AsciiShapePlan`].
    pub(in crate::paragraphs) fn from_plan(plan: &AsciiShapePlan) -> Option<Self> {
        if !plan.has_kern
            || plan.letter_spacing != 0.0
            || plan.word_spacing != 0.0
            || !(ROW_BOUND_MIN_SCALE..=ROW_BOUND_MAX_SCALE).contains(&plan.px_scale)
        {
            return None;
        }
        let upper = build_upper_table(plan)?;
        #[cfg(test)]
        ROW_BOUND_BUILDS.with(|c| c.set(c.get().saturating_add(1)));
        Some(Self { upper, px_scale: f64::from(plan.px_scale), misses: 0 })
    }

    /// Sums the per-byte font-unit upper bounds for `bytes`, returning `None` if `bytes` is empty,
    /// longer than [`ROW_BOUND_MAX_BYTES`], contains any unsupported byte, or overflows `u64`.
    #[inline]
    pub(in crate::paragraphs) fn row_units(&self, bytes: &[u8]) -> Option<u64> {
        if bytes.is_empty() || bytes.len() > ROW_BOUND_MAX_BYTES {
            return None;
        }
        let mut sum = 0_u64;
        for &b in bytes {
            let u = self.upper[usize::from(b)];
            if u == UNSUPPORTED_BOUND {
                return None;
            }
            sum = sum.checked_add(u64::from(u))?;
        }
        Some(sum)
    }

    /// Returns `true` when `current_max` is a finite positive single-line width and the bounded
    /// pixel sum is strictly below `ROW_BOUND_MARGIN * current_max`, proving `bytes` cannot raise
    /// `current_max` or fail `fits_one_line`.
    ///
    /// Resets the miss counter on a hit and stops attempting after [`ROW_BOUND_MAX_MISSES`]
    /// consecutive misses.
    #[inline]
    pub(in crate::paragraphs) fn try_skip(
        &mut self,
        bytes: &[u8],
        current_max: f32,
        max_width: Option<f32>,
    ) -> bool {
        if self.misses >= ROW_BOUND_MAX_MISSES {
            return false;
        }
        if !(current_max.is_finite()
            && current_max > 0.0
            && AsciiLine::fits_one_line(current_max, max_width))
        {
            return false;
        }
        let hit = self.row_units(bytes).is_some_and(|units| {
            let bound_px = (units as f64) * self.px_scale;
            bound_px < ROW_BOUND_MARGIN * f64::from(current_max)
        });
        if hit {
            self.misses = 0;
            #[cfg(test)]
            ROW_BOUND_HITS.with(|c| c.set(c.get().saturating_add(1)));
        } else {
            self.misses = self.misses.saturating_add(1);
            #[cfg(test)]
            ROW_BOUND_MISSES.with(|c| c.set(c.get().saturating_add(1)));
        }
        hit
    }

    /// Whether consecutive misses have reached [`ROW_BOUND_MAX_MISSES`].
    #[inline]
    pub(in crate::paragraphs) const fn is_exhausted(&self) -> bool {
        self.misses >= ROW_BOUND_MAX_MISSES
    }

    /// Like [`Self::try_skip`], requiring exact equality of the waiting run's two width maxima
    /// (`widths[0].to_bits() == widths[1].to_bits()`) and clearing `slot` to `None` once
    /// exhausted so the rest of the scan skips the bound check in one branch.
    #[inline]
    pub(in crate::paragraphs) fn try_skip_slot(
        slot: &mut Option<Self>,
        bytes: &[u8],
        widths: [f32; 2],
        max_width: Option<f32>,
    ) -> bool {
        if widths[0].to_bits() != widths[1].to_bits() {
            return false;
        }
        let Some(rb) = slot.as_mut() else { return false };
        if rb.try_skip(bytes, widths[0], max_width) {
            return true;
        }
        if rb.is_exhausted() {
            *slot = None;
        }
        false
    }

    #[cfg(test)]
    pub(in crate::paragraphs) const fn entry(&self, b: u8) -> Option<u32> {
        let u = self.upper[b as usize];
        if u == UNSUPPORTED_BOUND { None } else { Some(u) }
    }

    #[cfg(test)]
    pub(in crate::paragraphs) const fn from_raw(upper: [u32; 256], px_scale: f64) -> Self {
        Self { upper, px_scale, misses: 0 }
    }

    #[cfg(test)]
    pub(in crate::paragraphs) const fn px_scale(&self) -> f64 {
        self.px_scale
    }
}
