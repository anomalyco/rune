//! Certified exact-wrap measurement for proportional printable-ASCII rows rejected by
//! `AsciiShapeTable::can_shape` (such as Inter `->` and `=>` contextual rules).
//!
//! A row is deferred only when audited run-length-scoped `[min, max]` font-unit bounds (with
//! directed `f32` rounding slack) prove the wrap count and every line-break byte position are
//! identical to full shaping and to [`FixedWrapCfg::for_each_visual_line`].

#![forbid(unsafe_code)]

use crate::engine::ascii_table::{AdvanceBounds, ExactMasks, SegmentPlan, UNBOUNDED_ADVANCE, has_byte};

use super::ascii::{AsciiPairTable, AsciiShapePlan};
use super::fixed_wrap::{PROP_WRAP_MAX_BYTES, is_soft_wrap_before, printable_ascii_mask};
use super::{AsciiLine, AsciiPairCache, FixedWrapCfg, FixedWrapMetrics, advance_waiting_y};

#[inline]
fn f64_to_f32_down(x: f64) -> f32 {
    let v = x as f32;
    if f64::from(v) > x { v.next_down() } else { v }
}

#[inline]
fn f64_to_f32_up(x: f64) -> f32 {
    let v = x as f32;
    if f64::from(v) < x { v.next_up() } else { v }
}

/// Bounds `(units as f32) * px_scale + extra` from below by rounding the multiplication and the
/// spacing addition separately in `f32`, so negative tracking cancellation cannot mask pre-add
/// multiplication rounding. `mul_ulps` supplies extra ULP slack on the product (`1` for a single
/// glyph, `run_len` for a multi-glyph ligature run).
#[inline]
fn f32_px_down(units: i64, px_scale: f32, extra: f64, mul_ulps: usize) -> f32 {
    let mut mul = f64_to_f32_down((units as f64) * f64::from(px_scale));
    for _ in 0..mul_ulps {
        mul = mul.next_down();
    }
    f64_to_f32_down(f64::from(mul) + extra).next_down()
}

/// Upper-bound counterpart to [`f32_px_down`].
#[inline]
fn f32_px_up(units: i64, px_scale: f32, extra: f64, mul_ulps: usize) -> f32 {
    let mut mul = f64_to_f32_up((units as f64) * f64::from(px_scale));
    for _ in 0..mul_ulps {
        mul = mul.next_up();
    }
    f64_to_f32_up(f64::from(mul) + extra).next_up()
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

/// Certified mid-word emergency break for an overflowing first word under `wrap_anywhere`.
#[derive(Clone, Copy)]
struct MidBreak {
    idx: usize,
    exact_x: f32,
}

enum BoundedOutcome {
    Done(Option<FixedWrapMetrics>),
    NeedsExact,
}

/// Conservative `[w_lo, w_hi]` interval for a dirty visual line's `line.advance - hanging_advance`
/// width, preserving IEEE-754 `f32` rounding slack from `align::compute_hanging_whitespace`
/// (`ca - (ca - ca.min(x - avail).max(0.0))`) and forward-vs-reverse trailing-whitespace sums.
#[allow(clippy::too_many_arguments)]
fn dirty_line_width_bounds(
    lox: f32,
    hix: f32,
    nonws_lo: f32,
    nonws_hi: f32,
    ws_count: usize,
    trail_hi: f32,
    has_nonws: bool,
    avail: f32,
    is_final: bool,
) -> Option<(f32, f32)> {
    if !(lox.is_finite()
        && hix.is_finite()
        && nonws_lo.is_finite()
        && nonws_hi.is_finite()
        && trail_hi.is_finite()
        && lox <= hix
        && nonws_lo <= nonws_hi)
    {
        return None;
    }
    if ws_count == 0 || (is_final && hix <= avail) {
        return Some((lox, hix));
    }
    let scale_x = if is_final { hix.max(avail) } else { hix };
    let ulp_x = f64::from(scale_x.next_up()) - f64::from(scale_x);
    let ulp_c = f64::from(trail_hi.next_up()) - f64::from(trail_hi);
    if !(ulp_x.is_finite() && ulp_c.is_finite()) {
        return None;
    }
    let ws_slack = ((ws_count as f64) + 2.0) * ulp_x + ulp_c;
    let (raw_lo, raw_hi) = if !is_final {
        (
            if has_nonws { (f64::from(nonws_lo) - ws_slack).max(0.0) } else { 0.0 },
            if has_nonws { f64::from(nonws_hi) + ws_slack } else { ws_slack },
        )
    } else {
        // Bound the rounding error of `ov = x - avail`, `ca - (ca - min(ca, ov))`, and `x - hang`
        // so `w_hi` never underestimates a rounded hanging-whitespace subtraction above `avail`.
        let hang_slack = 3.0 * ulp_x + 2.0 * ulp_c;
        let av_lo = f64::from(lox.min(avail)) - hang_slack;
        let av_hi = f64::from(hix.min(avail)) + hang_slack;
        let nw_lo = if has_nonws { f64::from(nonws_lo) - ws_slack - hang_slack } else { 0.0 };
        let nw_hi = if has_nonws {
            f64::from(nonws_hi) + ws_slack + hang_slack
        } else {
            ws_slack + hang_slack
        };
        (av_lo.max(nw_lo).max(0.0), av_hi.max(nw_hi))
    };
    let w_lo = f64_to_f32_down(raw_lo).min(hix);
    let w_hi = f64_to_f32_up(raw_hi).min(hix);
    (w_lo.is_finite() && w_hi.is_finite() && w_lo <= w_hi).then_some((w_lo, w_hi))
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
    /// whose width interval straddles `max_width` or any overflowing ligature run with an interior
    /// soft-break opportunity fails closed. An overflowing first word under `wrap_anywhere` breaks
    /// mid-word only when every byte from `line_start` through the overflowing byte `brk` is a
    /// non-space single-byte cluster (`rl == 1`), `prefix_hi[..brk] <= max_width` (for
    /// `brk > line_start + 1`), and `prefix_lo[..=brk] > max_width`, and the entire row is
    /// advance-invariant (so unshaped selection fallback past `MAX_RANGE_SHAPED_LINES` remains
    /// bit-for-bit identical to full shaping); otherwise it fails closed.
    /// Returns an empty break-validity interval so callers never cache `!can_shape` rows.
    pub(in crate::paragraphs) fn measure_bounded_line(
        self,
        ascii: &AsciiLine,
        words: &str,
        pairs: Option<&AsciiPairCache>,
    ) -> Option<FixedWrapMetrics> {
        self.measure_bounded_line_inner(ascii, words, pairs, false)
    }

    /// Like [`Self::measure_bounded_line`], additionally failing closed (`None`) unless both
    /// `width` and `full_width` are proven exact (`lo == hi`, for example when an all-clean line
    /// dominates every dirty line's upper bound).
    pub(in crate::paragraphs) fn measure_bounded_line_exact_width(
        self,
        ascii: &AsciiLine,
        words: &str,
        pairs: Option<&AsciiPairCache>,
    ) -> Option<FixedWrapMetrics> {
        self.measure_bounded_line_inner(ascii, words, pairs, true)
    }

    fn measure_bounded_line_inner(
        self,
        ascii: &AsciiLine,
        words: &str,
        pairs: Option<&AsciiPairCache>,
        require_exact_width: bool,
    ) -> Option<FixedWrapMetrics> {
        let bytes = words.as_bytes();
        let (plan, bounds, mask) = self.bounded_context(ascii, bytes)?;
        let seg_plan = plan.table.plan_segments(bytes, mask, true, true);
        let pair_table = pairs.and_then(|c| c.exact_table(ascii));
        let cached = bounds.exact_masks_if_init();
        match self.measure_bounded_line_pass(
            ascii,
            bytes,
            plan,
            bounds,
            seg_plan.as_ref(),
            pair_table,
            cached,
            require_exact_width,
        ) {
            BoundedOutcome::Done(res) => res,
            BoundedOutcome::NeedsExact => {
                let exact = plan
                    .face
                    .as_deref()
                    .and_then(|f| f.exact_masks(&plan.table))
                    .unwrap_or(&ExactMasks::EMPTY);
                match self.measure_bounded_line_pass(
                    ascii,
                    bytes,
                    plan,
                    bounds,
                    seg_plan.as_ref(),
                    pair_table,
                    Some(exact),
                    require_exact_width,
                ) {
                    BoundedOutcome::Done(res) => res,
                    BoundedOutcome::NeedsExact => None,
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_bounded_line_pass(
        self,
        ascii: &AsciiLine,
        bytes: &[u8],
        plan: &AsciiShapePlan,
        bounds: &AdvanceBounds,
        seg_plan: Option<&SegmentPlan>,
        pair_table: Option<&AsciiPairTable>,
        exact: Option<&ExactMasks>,
        require_exact_width: bool,
    ) -> BoundedOutcome {
        let fail = |deferred: bool| {
            if deferred { BoundedOutcome::NeedsExact } else { BoundedOutcome::Done(None) }
        };
        let dirty_spans = seg_plan.map(SegmentPlan::dirty_spans);
        let is_dirty = |idx: usize| -> bool {
            let Some(spans) = dirty_spans else {
                return true;
            };
            let p = spans.partition_point(|&(_, e)| (e as usize) <= idx);
            p < spans.len() && idx >= spans[p].0 as usize
        };
        let can_lig = |idx: usize| is_dirty(idx) && has_byte(bounds.ligature_mask, bytes[idx]);
        let is_single_run = |idx: usize| -> bool {
            !can_lig(idx)
                || (!idx.checked_sub(1).is_some_and(&can_lig)
                    && !(idx + 1 < bytes.len() && can_lig(idx + 1)))
        };
        let is_exact = |idx: usize, deferred: &mut bool| -> bool {
            let b1 = bytes[idx];
            let d1 = is_dirty(idx);
            let Some(&b2) = bytes.get(idx + 1) else {
                if !d1 || !has_byte(bounds.gsub_mutable_mask, b1) {
                    return true;
                }
                if !is_single_run(idx) {
                    return false;
                }
                let Some(em) = exact else {
                    *deferred = true;
                    return false;
                };
                return has_byte(em.single_tail, b1);
            };
            let d2 = is_dirty(idx + 1);
            if (!d1 && !d2)
                || (!has_byte(bounds.gsub_mutable_mask, b1)
                    && !has_byte(bounds.gsub_mutable_mask, b2))
            {
                return true;
            }
            if !(is_single_run(idx) && is_single_run(idx + 1)) {
                return false;
            }
            let Some(em) = exact else {
                *deferred = true;
                return false;
            };
            em.is_exact_single_pair(b1, b2)
        };
        let mut saw_deferred_exact = false;
        let adv_at = |idx: usize| -> f32 {
            let nxt = bytes.get(idx + 1).copied();
            pair_table.map_or_else(
                || ascii.exact_char_advance(bytes[idx], nxt),
                |t| t.advance(bytes[idx], nxt),
            )
        };
        let avail = self.max_width;
        let (mut line_start, mut i) = (0_usize, 0_usize);
        let (mut lox, mut hix, mut line_nonws_lo, mut line_nonws_hi) =
            (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut line_ws_count, mut line_trail_hi, mut line_has_nonws) = (0_usize, 0.0_f32, false);
        let (mut exact_x, mut exact_ws_start, mut line_clean) = (0.0_f32, 0_usize, true);
        let (mut used_mid_break, mut all_lines_clean) = (false, true);
        let (mut clean_w, mut clean_fw) = (0.0_f32, 0.0_f32);
        let (mut dirty_w_lo, mut dirty_w_hi) = (0.0_f32, 0.0_f32);
        let (mut dirty_fw_lo, mut dirty_fw_hi) = (0.0_f32, 0.0_f32);
        let mut lines = 0_u32;
        while i < bytes.len() {
            let w_start = i;
            let (mut cur_lo, mut cur_hi, mut nonws_lo, mut nonws_hi) = (lox, hix, lox, hix);
            let (mut cur_ws_count, mut cur_trail_hi, mut cur_line_has_nonws) =
                (line_ws_count, line_trail_hi, line_has_nonws);
            let (mut cur_exact_x, mut cur_exact_ws_start, mut cur_clean) =
                (exact_x, exact_ws_start, line_clean);
            let (mut has_nonws, mut has_amb) = (false, false);
            let mut mid_ok = w_start == line_start && self.wrap_anywhere;
            let mut mid_break: Option<MidBreak> = None;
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
                if mid_ok && (rl != 1 || bytes[j] == b' ') {
                    mid_ok = false;
                }
                let (prev_exact_x, prev_clean) = (cur_exact_x, cur_clean);
                if rl >= 2 && ((j + 1)..r).any(|k| is_soft_wrap_before(bytes, k)) {
                    has_amb = true;
                }
                let (alo, ahi, ulps) = if rl == 1 && is_exact(j, &mut saw_deferred_exact) {
                    let v = adv_at(j);
                    cur_exact_x += v;
                    if bytes[j] != b' ' {
                        cur_exact_ws_start = j + 1;
                    }
                    (v, v, 1_usize)
                } else if rl == 1 {
                    cur_clean = false;
                    let s = usize::from(bytes[j] - 0x20);
                    let (lu, hu) = (bounds.single_min[s], bounds.single_max[s]);
                    if !valid_bound_pair(lu, hu) {
                        return fail(saw_deferred_exact);
                    }
                    let ex = f64::from(plan.extra_for(bytes[j]));
                    (
                        f32_px_down(i64::from(lu), plan.px_scale, ex, 1),
                        f32_px_up(i64::from(hu), plan.px_scale, ex, 1),
                        2,
                    )
                } else {
                    cur_clean = false;
                    let (lo_t, hi_t) = if rl == 2 {
                        (&bounds.lig2_min, &bounds.lig2_max)
                    } else {
                        (&bounds.min, &bounds.max)
                    };
                    let (mut u_lo, mut u_hi) = (0_i64, 0_i64);
                    for &bk in &bytes[j..r] {
                        if bk == b' ' {
                            return BoundedOutcome::Done(None);
                        }
                        let s = usize::from(bk - 0x20);
                        let (lu, hu) = (lo_t[s], hi_t[s]);
                        if !valid_bound_pair(lu, hu) {
                            return BoundedOutcome::Done(None);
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
                        f32_px_down(u_lo, plan.px_scale, ex_lo, rl),
                        f32_px_up(u_hi, plan.px_scale, ex_hi, rl),
                        2 * rl + 1,
                    )
                };
                if !(alo > 0.0 && ahi.is_finite() && alo <= ahi) {
                    return fail(saw_deferred_exact);
                }
                cur_lo = step_lo(cur_lo, alo, ulps);
                cur_hi = step_hi(cur_hi, ahi, ulps);
                if !(cur_lo > 0.0 && cur_hi.is_finite()) {
                    return fail(saw_deferred_exact);
                }
                if rl >= 2 || bytes[j] != b' ' {
                    has_nonws = true;
                    nonws_lo = cur_lo;
                    nonws_hi = cur_hi;
                    cur_ws_count = 0;
                    cur_trail_hi = 0.0;
                    cur_line_has_nonws = true;
                } else {
                    cur_ws_count = cur_ws_count.saturating_add(1);
                    cur_trail_hi = step_hi(cur_trail_hi, ahi, ulps);
                }
                if mid_ok && j > line_start && cur_hi > avail {
                    if cur_lo <= avail || !prev_clean {
                        return fail(saw_deferred_exact);
                    }
                    mid_break = Some(MidBreak { idx: j, exact_x: prev_exact_x });
                    break;
                }
                j = r;
            }
            if w_start == line_start && nonws_hi > avail {
                if let Some(mb) = mid_break {
                    used_mid_break = true;
                    clean_w = clean_w.max(mb.exact_x);
                    clean_fw = clean_fw.max(mb.exact_x);
                    lines = lines.saturating_add(1);
                    line_start = mb.idx;
                    i = mb.idx;
                    (lox, hix, line_nonws_lo, line_nonws_hi) = (0.0, 0.0, 0.0, 0.0);
                    (line_ws_count, line_trail_hi, line_has_nonws) = (0, 0.0, false);
                    (exact_x, exact_ws_start, line_clean) = (0.0, mb.idx, true);
                    continue;
                }
                if has_amb || self.wrap_anywhere {
                    return fail(saw_deferred_exact);
                }
            }
            if w_start == line_start || !has_nonws || nonws_hi <= avail {
                lox = cur_lo;
                hix = cur_hi;
                exact_x = cur_exact_x;
                exact_ws_start = cur_exact_ws_start;
                line_clean = cur_clean;
                (line_ws_count, line_trail_hi, line_has_nonws) =
                    (cur_ws_count, cur_trail_hi, cur_line_has_nonws);
                if has_nonws {
                    line_nonws_lo = nonws_lo;
                    line_nonws_hi = nonws_hi;
                }
                i = j;
            } else if nonws_lo > avail {
                if has_amb {
                    return BoundedOutcome::Done(None);
                }
                all_lines_clean &= line_clean;
                if line_clean {
                    let mut hang = 0.0_f32;
                    let mut k = w_start;
                    while k > exact_ws_start {
                        k -= 1;
                        hang += adv_at(k);
                    }
                    clean_w = clean_w.max(exact_x - hang);
                    clean_fw = clean_fw.max(exact_x);
                } else {
                    let Some((wl, wh)) = dirty_line_width_bounds(
                        lox,
                        hix,
                        line_nonws_lo,
                        line_nonws_hi,
                        line_ws_count,
                        line_trail_hi,
                        line_has_nonws,
                        avail,
                        false,
                    ) else {
                        return fail(saw_deferred_exact);
                    };
                    dirty_w_lo = dirty_w_lo.max(wl);
                    dirty_w_hi = dirty_w_hi.max(wh);
                    dirty_fw_lo = dirty_fw_lo.max(lox);
                    dirty_fw_hi = dirty_fw_hi.max(hix);
                }
                lines = lines.saturating_add(1);
                line_start = w_start;
                i = w_start;
                (lox, hix, line_nonws_lo, line_nonws_hi) = (0.0, 0.0, 0.0, 0.0);
                (line_ws_count, line_trail_hi, line_has_nonws) = (0, 0.0, false);
                (exact_x, exact_ws_start, line_clean) = (0.0, w_start, true);
            } else {
                return fail(saw_deferred_exact);
            }
        }
        if line_start < bytes.len() {
            all_lines_clean &= line_clean;
            if line_clean {
                let hang = if exact_ws_start == line_start || exact_ws_start >= bytes.len() {
                    0.0
                } else {
                    let mut ca = 0.0_f32;
                    let mut k = bytes.len();
                    while k > exact_ws_start {
                        k -= 1;
                        ca += adv_at(k);
                    }
                    ca - (ca - ca.min(exact_x - avail).max(0.0))
                };
                clean_w = clean_w.max(exact_x - hang);
                clean_fw = clean_fw.max(exact_x);
            } else {
                let Some((wl, wh)) = dirty_line_width_bounds(
                    lox,
                    hix,
                    line_nonws_lo,
                    line_nonws_hi,
                    line_ws_count,
                    line_trail_hi,
                    line_has_nonws,
                    avail,
                    true,
                ) else {
                    return fail(saw_deferred_exact);
                };
                dirty_w_lo = dirty_w_lo.max(wl);
                dirty_w_hi = dirty_w_hi.max(wh);
                dirty_fw_lo = dirty_fw_lo.max(lox);
                dirty_fw_hi = dirty_fw_hi.max(hix);
            }
            lines = lines.saturating_add(1);
        }
        if lines < 2 {
            return BoundedOutcome::Done(None);
        }
        if used_mid_break && !all_lines_clean {
            return fail(saw_deferred_exact);
        }
        let width_lo = clean_w.max(dirty_w_lo);
        let width_hi = clean_w.max(dirty_w_hi);
        let full_width_lo = clean_fw.max(dirty_fw_lo);
        let full_width_hi = clean_fw.max(dirty_fw_hi);
        if require_exact_width && (width_hi > width_lo || full_width_hi > full_width_lo) {
            return fail(saw_deferred_exact);
        }
        let height = advance_waiting_y(0.0, lines, ascii.height) as f32;
        BoundedOutcome::Done(Some(FixedWrapMetrics {
            height,
            widths: [width_hi, full_width_hi],
            lines,
            has_tab: false,
            w_lo: f32::INFINITY,
            w_hi: 0.0,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{f32_px_down, f32_px_up, step_hi, step_lo};

    #[test]
    fn f32_px_bounds_cover_negative_tracking_cancellation() {
        let u = 411_i64;
        let scale = 0.02_f32;
        let spacing = -7.82_f32;
        let width = 2.0_f32;

        // Actual shaping rounds the multiplication to `f32` before adding negative tracking.
        let actual_adv = (u as f32) * scale + spacing;
        let mut actual_sum = 0.0_f32;
        for _ in 0..5 {
            actual_sum += actual_adv;
        }
        assert!(
            actual_sum > width,
            "expected 5 actual advances ({actual_sum}) to exceed {width}"
        );

        let lo = f32_px_down(u, scale, f64::from(spacing), 1);
        let hi = f32_px_up(u, scale, f64::from(spacing), 1);
        assert!(lo > 0.0 && lo <= actual_adv && actual_adv <= hi);

        let (mut sum_lo, mut sum_hi, mut raw_hi) = (0.0_f32, 0.0_f32, 0.0_f32);
        for _ in 0..5 {
            sum_lo = step_lo(sum_lo, lo, 2);
            sum_hi = step_hi(sum_hi, hi, 2);
            raw_hi += hi;
        }
        assert!(sum_lo <= actual_sum && actual_sum <= raw_hi && raw_hi <= sum_hi);
        assert!(
            sum_hi > width,
            "upper bound ({sum_hi}) must exceed {width} so wrap does not certify"
        );

        // Multi-glyph ligature runs scale multiplication slack with `run_len`.
        let actual_3 = (actual_adv + actual_adv) + actual_adv;
        let lo3 = f32_px_down(3 * u, scale, f64::from(spacing) * 3.0, 3);
        let hi3 = f32_px_up(3 * u, scale, f64::from(spacing) * 3.0, 3);
        assert!(lo3 <= actual_3 && actual_3 <= hi3);
    }
}
