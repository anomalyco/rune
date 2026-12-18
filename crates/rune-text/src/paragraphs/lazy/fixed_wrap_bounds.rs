//! Certified exact-wrap measurement for proportional printable-ASCII rows rejected by
//! `AsciiShapeTable::can_shape` (such as Inter `->` and `=>` contextual rules).
//!
//! A row is deferred only when audited run-length-scoped `[min, max]` font-unit bounds (with
//! directed `f32` rounding slack) prove the wrap count and every line-break byte position are
//! identical to full shaping and to [`FixedWrapCfg::for_each_visual_line`].

#![forbid(unsafe_code)]

use crate::engine::ascii_table::{AdvanceBounds, SegmentPlan, UNBOUNDED_ADVANCE, has_byte};

use super::ascii::AsciiShapePlan;
use super::fixed_wrap::{PROP_WRAP_MAX_BYTES, is_soft_wrap_before, printable_ascii_mask};
use super::{AsciiLine, AsciiPairCache, FixedWrapCfg, FixedWrapMetrics, advance_waiting_y};

#[inline]
fn f32_px_down(units: i64, px_scale: f32, extra: f64) -> f32 {
    let exact = (units as f64) * f64::from(px_scale) + extra;
    let v = exact as f32;
    (if f64::from(v) > exact {
        v.next_down()
    } else {
        v
    })
    .next_down()
}

#[inline]
fn f32_px_up(units: i64, px_scale: f32, extra: f64) -> f32 {
    let exact = (units as f64) * f64::from(px_scale) + extra;
    let v = exact as f32;
    (if f64::from(v) < exact { v.next_up() } else { v }).next_up()
}

#[inline]
fn step_lo(x: f32, d: f32, ulps: usize) -> f32 {
    let mut v = x + d;
    for _ in 0..ulps {
        v = v.next_down();
    }
    v
}

#[inline]
fn step_hi(x: f32, d: f32, ulps: usize) -> f32 {
    let mut v = x + d;
    for _ in 0..ulps {
        v = v.next_up();
    }
    v
}

#[inline]
fn valid_bound_pair(lo: i32, hi: i32) -> bool {
    (0..UNBOUNDED_ADVANCE).contains(&lo) && (0..UNBOUNDED_ADVANCE).contains(&hi) && lo <= hi
}

impl FixedWrapCfg {
    fn bounded_context<'a>(
        self,
        ascii: &'a AsciiLine,
        bytes: &[u8],
    ) -> Option<(&'a AsciiShapePlan, &'a AdvanceBounds, u128)> {
        if !self.proportional || bytes.is_empty() || bytes.len() > PROP_WRAP_MAX_BYTES {
            return None;
        }
        let plan = ascii.shape_plan.as_ref().filter(|p| p.face.is_some())?;
        let bounds = plan.table.advance_bounds().filter(|b| !b.has_pair_value2)?;
        let mask = printable_ascii_mask(bytes)?;
        if (mask & !plan.table.eligible_mask) != 0 {
            return None;
        }
        let mut bits = mask >> 0x20;
        while bits != 0 {
            let s = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if !valid_bound_pair(bounds.min[s], bounds.max[s]) {
                return None;
            }
        }
        Some((plan, bounds, mask))
    }

    /// Whether a proportional printable-ASCII (`0x20..=0x7E`) row rejected by
    /// [`Self::can_defer_printable`] satisfies the static prerequisites for exact-wrap bound
    /// certification (audited min/max advance bounds, on-demand fallback face for hit-test and
    /// selection parity, no `value_format2` pair kerning, and all bytes eligible).
    #[inline]
    pub(in crate::paragraphs) fn can_defer_bounded_printable(
        self,
        ascii: &AsciiLine,
        bytes: &[u8],
    ) -> bool {
        self.bounded_context(ascii, bytes).is_some()
    }

    /// Measures a genuinely wrapping (`lines >= 2`) proportional printable-ASCII row rejected by
    /// `can_shape`, returning `Some` **only** when lower and upper advance bounds prove the wrap
    /// count and every line-break byte position are identical to full shaping and to
    /// [`Self::for_each_visual_line`].
    ///
    /// Clean bytes (outside all `plan_segments` dirty spans, or outside `gsub_mutable_mask` along
    /// with their right neighbor) use exact `plan.char_advance`; dirty mutable bytes use the
    /// audited run-length-scoped `[min, max]` bounds with directed `f32` rounding slack. Any word
    /// whose width interval straddles `max_width`, any overflowing ligature run with an interior
    /// soft-break opportunity, or any overflowing first word under `wrap_anywhere` fails closed.
    /// Returns an empty break-validity interval so callers never cache `!can_shape` rows.
    pub(in crate::paragraphs) fn measure_bounded_line(
        self,
        ascii: &AsciiLine,
        words: &str,
        pairs: Option<&AsciiPairCache>,
    ) -> Option<FixedWrapMetrics> {
        let bytes = words.as_bytes();
        let (plan, bounds, mask) = self.bounded_context(ascii, bytes)?;
        let seg_plan = plan.table.plan_segments(bytes, mask, true, true);
        let dirty_spans = seg_plan.as_ref().map(SegmentPlan::dirty_spans);
        let is_dirty = |idx: usize| -> bool {
            let Some(spans) = dirty_spans else {
                return true;
            };
            let p = spans.partition_point(|&(_, e)| (e as usize) <= idx);
            p < spans.len() && idx >= spans[p].0 as usize
        };
        let is_exact = |idx: usize| -> bool {
            let nxt = bytes.get(idx + 1).copied();
            (!is_dirty(idx) && nxt.is_none_or(|_| !is_dirty(idx + 1)))
                || (!has_byte(bounds.gsub_mutable_mask, bytes[idx])
                    && nxt.is_none_or(|nb| !has_byte(bounds.gsub_mutable_mask, nb)))
        };
        let can_lig = |idx: usize| is_dirty(idx) && has_byte(bounds.ligature_mask, bytes[idx]);
        let pair_table = pairs.and_then(|c| c.exact_table(ascii));
        let avail = self.max_width;
        let (mut line_start, mut i) = (0_usize, 0_usize);
        let (mut lox, mut hix, mut line_nonws_hi) = (0.0_f32, 0.0_f32, 0.0_f32);
        let (mut width, mut full_width, mut lines) = (0.0_f32, 0.0_f32, 0_u32);
        while i < bytes.len() {
            let w_start = i;
            let (mut cur_lo, mut cur_hi, mut nonws_lo, mut nonws_hi) = (lox, hix, lox, hix);
            let (mut has_nonws, mut has_amb) = (false, false);
            let mut j = i;
            while j < bytes.len() {
                if j > w_start && is_soft_wrap_before(bytes, j) {
                    break;
                }
                let mut r = j + 1;
                if can_lig(j) {
                    while r < bytes.len() && can_lig(r) {
                        r += 1;
                    }
                }
                let rl = r - j;
                if rl >= 2 && ((j + 1)..r).any(|k| is_soft_wrap_before(bytes, k)) {
                    has_amb = true;
                }
                let (alo, ahi, ulps) = if rl == 1 && is_exact(j) {
                    let nxt = bytes.get(j + 1).copied();
                    let v = pair_table.map_or_else(
                        || ascii.exact_char_advance(bytes[j], nxt),
                        |t| t.advance(bytes[j], nxt),
                    );
                    (v, v, 1_usize)
                } else if rl == 1 {
                    let s = usize::from(bytes[j] - 0x20);
                    let (lu, hu) = (bounds.single_min[s], bounds.single_max[s]);
                    if !valid_bound_pair(lu, hu) {
                        return None;
                    }
                    let ex = f64::from(plan.extra_for(bytes[j]));
                    (
                        f32_px_down(i64::from(lu), plan.px_scale, ex),
                        f32_px_up(i64::from(hu), plan.px_scale, ex),
                        2,
                    )
                } else {
                    let (lo_t, hi_t) = if rl == 2 {
                        (&bounds.lig2_min, &bounds.lig2_max)
                    } else {
                        (&bounds.min, &bounds.max)
                    };
                    let (mut u_lo, mut u_hi) = (0_i64, 0_i64);
                    for &bk in &bytes[j..r] {
                        if bk == b' ' {
                            return None;
                        }
                        let s = usize::from(bk - 0x20);
                        let (lu, hu) = (lo_t[s], hi_t[s]);
                        if !valid_bound_pair(lu, hu) {
                            return None;
                        }
                        u_lo += i64::from(lu);
                        u_hi += i64::from(hu);
                    }
                    let ls = plan.letter_spacing;
                    let (ex_lo, ex_hi) = if ls == 0.0 {
                        (0.0, 0.0)
                    } else {
                        let a = f64::from(ls);
                        let b = a * (rl as f64);
                        (a.min(b), a.max(b))
                    };
                    (
                        f32_px_down(u_lo, plan.px_scale, ex_lo),
                        f32_px_up(u_hi, plan.px_scale, ex_hi),
                        2 * rl + 1,
                    )
                };
                if !(alo > 0.0 && ahi.is_finite() && alo <= ahi) {
                    return None;
                }
                cur_lo = step_lo(cur_lo, alo, ulps);
                cur_hi = step_hi(cur_hi, ahi, ulps);
                if !(cur_lo > 0.0 && cur_hi.is_finite()) {
                    return None;
                }
                if rl >= 2 || bytes[j] != b' ' {
                    has_nonws = true;
                    nonws_lo = cur_lo;
                    nonws_hi = cur_hi;
                }
                j = r;
            }
            if w_start == line_start || !has_nonws || nonws_hi <= avail {
                if w_start == line_start && nonws_hi > avail && (has_amb || self.wrap_anywhere) {
                    return None;
                }
                lox = cur_lo;
                hix = cur_hi;
                if has_nonws {
                    line_nonws_hi = nonws_hi;
                }
                i = j;
            } else if nonws_lo > avail {
                if has_amb {
                    return None;
                }
                width = width.max(line_nonws_hi);
                full_width = full_width.max(hix);
                lines = lines.saturating_add(1);
                (line_start, i, lox, hix, line_nonws_hi) = (w_start, w_start, 0.0, 0.0, 0.0);
            } else {
                return None;
            }
        }
        if line_start < bytes.len() {
            width = width.max(hix.min(avail).max(line_nonws_hi));
            full_width = full_width.max(hix);
            lines = lines.saturating_add(1);
        }
        if lines < 2 {
            return None;
        }
        let height = advance_waiting_y(0.0, lines, ascii.height) as f32;
        Some(FixedWrapMetrics {
            height,
            widths: [width, full_width],
            lines,
            has_tab: false,
            w_lo: f32::INFINITY,
            w_hi: 0.0,
        })
    }
}
