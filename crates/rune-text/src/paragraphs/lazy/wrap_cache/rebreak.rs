//! Cached per-row re-breaking for retained span-free `fixed_wrap` waiting runs.

#![forbid(unsafe_code)]

#[cfg(test)]
use std::cell::Cell;

use super::super::super::{Flow, Found, RUN_LINES, keying};
use super::super::ascii::AsciiPairTable;
use super::super::fixed_wrap::printable_ascii_mask;
use super::super::{
    AsciiLine, AsciiPairCache, FixedWrapCfg, FixedWrapMetrics, advance_waiting_y, printable,
};
use super::groups::{BreakGroupPlan, MonoCellSums, measure_break_groups, pair_break};
use super::{FixedWrapCache, WrapCacheCursor, WrapCacheStamp, WrapStage};

/// Minimum and maximum source-row byte lengths eligible for the overflow-only forward `f32`
/// `wrap_anywhere` scan (keeps the stack prefix buffer at `516` bytes and avoids short-row churn).
pub(super) const OVERFLOW_MIN_BYTES: usize = 24;
pub(super) const OVERFLOW_MAX_BYTES: usize = 128;

#[cfg(test)]
thread_local! {
    static WRAP_CACHE_ROW_HITS: Cell<usize> = const { Cell::new(0) };
    static WRAP_CACHE_ROW_MISSES: Cell<usize> = const { Cell::new(0) };
    static WRAP_CACHE_GROUP_HITS: Cell<usize> = const { Cell::new(0) };
    static WRAP_CACHE_RUN_DIGEST_HITS: Cell<usize> = const { Cell::new(0) };
    static WRAP_CACHE_RUN_REHASHES: Cell<usize> = const { Cell::new(0) };
    static OVERFLOW_SCAN_HITS: Cell<usize> = const { Cell::new(0) };
    static OVERFLOW_KEYING_HITS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_wrap_cache_row_hits() -> usize { WRAP_CACHE_ROW_HITS.with(|c| c.replace(0)) }
#[cfg(test)]
pub(in crate::paragraphs) fn take_wrap_cache_row_misses() -> usize { WRAP_CACHE_ROW_MISSES.with(|c| c.replace(0)) }
#[cfg(test)]
pub(in crate::paragraphs) fn take_wrap_cache_group_hits() -> usize { WRAP_CACHE_GROUP_HITS.with(|c| c.replace(0)) }
#[cfg(test)]
pub(in crate::paragraphs) fn take_wrap_cache_run_digest_hits() -> usize { WRAP_CACHE_RUN_DIGEST_HITS.with(|c| c.replace(0)) }
#[cfg(test)]
pub(in crate::paragraphs) fn take_wrap_cache_run_rehashes() -> usize { WRAP_CACHE_RUN_REHASHES.with(|c| c.replace(0)) }

#[inline]
fn record_group_hit() {
    #[cfg(test)]
    WRAP_CACHE_GROUP_HITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[inline]
fn record_rebreak_counters(_hits: usize, _misses: usize, _group_hits: usize, _digest_hits: usize, _rehashes: usize) {
    #[cfg(test)]
    {
        if _hits != 0 { WRAP_CACHE_ROW_HITS.with(|c| c.set(c.get().saturating_add(_hits))); }
        if _misses != 0 { WRAP_CACHE_ROW_MISSES.with(|c| c.set(c.get().saturating_add(_misses))); }
        if _group_hits != 0 { WRAP_CACHE_GROUP_HITS.with(|c| c.set(c.get().saturating_add(_group_hits))); }
        if _digest_hits != 0 { WRAP_CACHE_RUN_DIGEST_HITS.with(|c| c.set(c.get().saturating_add(_digest_hits))); }
        if _rehashes != 0 { WRAP_CACHE_RUN_REHASHES.with(|c| c.set(c.get().saturating_add(_rehashes))); }
    }
}

#[inline]
fn record_overflow_scan_hits(_n: usize) {
    #[cfg(test)]
    if _n != 0 {
        OVERFLOW_SCAN_HITS.with(|c| c.set(c.get().saturating_add(_n)));
    }
}

#[inline]
fn record_overflow_keying_hit() {
    #[cfg(test)]
    OVERFLOW_KEYING_HITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[inline]
fn overflow_cfg_ok(ascii: &AsciiLine, fw: FixedWrapCfg) -> bool {
    fw.proportional
        && fw.wrap_anywhere
        && ascii.all_positive
        && fw.max_width.is_finite()
        && fw.max_width > 0.0
        && ascii.shape_plan.as_ref().is_some_and(|sp| sp.has_kern)
}

/// Measures a pre-validated printable-ASCII (`0x20..0x7f`), tab-free, proportional `wrap_anywhere`
/// row using sequential forward `f32` accumulation, searching for a soft or emergency break only on
/// overflow.
///
/// Reproduces `FixedWrapCfg::measure_validated_bytes` to 0 ULP (including `widths`, `height`,
/// `lines`, and `[w_lo, w_hi)`) as well as exact visual-line break indices, returning `None` if any
/// pair/tail advance is non-positive/non-finite or any prefix/lookahead sum overflows `f32` so the
/// caller falls back to the baseline scanner.
fn measure_overflow_inner(
    avail: f32,
    line_h: f32,
    bytes: &[u8],
    pair_table: &AsciiPairTable,
    px: &mut [f32; OVERFLOW_MAX_BYTES + 1],
    mut on_break: impl FnMut(usize, usize),
) -> Option<FixedWrapMetrics> {
    let n = bytes.len();
    debug_assert!((OVERFLOW_MIN_BYTES..=OVERFLOW_MAX_BYTES).contains(&n));
    let last = n - 1;
    let adv_at = |idx: usize| -> f32 { pair_table.advance(bytes[idx], bytes.get(idx + 1).copied()) };
    let sum_ws_rev = |ws_start: usize, end: usize| -> f32 {
        let mut sum = 0.0_f32;
        let mut j = end;
        while j > ws_start {
            j -= 1;
            sum += adv_at(j);
        }
        sum
    };
    let (mut width, mut full_width, mut lines) = (0.0_f32, 0.0_f32, 0u32);
    let (mut w_lo, mut w_hi, mut valid) = (0.0_f32, f32::INFINITY, true);
    let mut line_start = 0usize;
    while line_start < n {
        let mut cur_x = 0.0_f32;
        let mut k = line_start;
        let mut overflow_next_x = 0.0_f32;
        while k < last {
            px[k] = cur_x;
            let b = bytes[k];
            let adv = pair_table.advance(b, Some(bytes[k + 1]));
            let next_x = cur_x + adv;
            if !(adv > 0.0 && next_x.is_finite()) {
                return None;
            }
            if next_x > avail && b != b' ' && k > line_start {
                overflow_next_x = next_x;
                break;
            }
            cur_x = next_x;
            k += 1;
        }
        if k == last {
            px[last] = cur_x;
            let b = bytes[last];
            let adv = pair_table.advance(b, None);
            let next_x = cur_x + adv;
            if !(adv > 0.0 && next_x.is_finite()) {
                return None;
            }
            if next_x > avail && b != b' ' && last > line_start {
                overflow_next_x = next_x;
            } else {
                cur_x = next_x;
                k = n;
            }
        }
        if k == n {
            let mut ws_start = n;
            while ws_start > line_start && bytes[ws_start - 1] == b' ' {
                ws_start -= 1;
            }
            // Under `wrap_anywhere` with positive advances, `has_break_opp` becomes true at
            // `line_start + 1`, so `cur_fit_req` is the prefix width after the last non-space byte
            // strictly past `line_start` (i.e. `ws_start >= line_start + 2`).
            if ws_start >= line_start + 2 {
                w_lo = w_lo.max(if ws_start == n { cur_x } else { px[ws_start] });
            }
            let hanging = if ws_start < n {
                if cur_x <= avail {
                    w_lo = w_lo.max(cur_x);
                } else {
                    valid = false;
                }
                let ca = sum_ws_rev(ws_start, n);
                ca - (ca - ca.min(cur_x - avail).max(0.0))
            } else {
                0.0
            };
            width = width.max(cur_x - hanging);
            full_width = full_width.max(cur_x);
            lines = lines.saturating_add(1);
            on_break(line_start, n);
            break;
        }
        // Overflow at `k > line_start` with `bytes[k] != b' '`: locate the last soft break in
        // `(line_start + 1)..=k`, or take the emergency cut directly at `k`.
        let mut s = k;
        while s > line_start && !pair_break(bytes, s) {
            s -= 1;
        }
        let (bp_idx, bp_x) = if s > line_start {
            let mut look_x = overflow_next_x;
            let mut word_max_x = overflow_next_x;
            let mut j = k + 1;
            while j < n && !pair_break(bytes, j) {
                let bj = bytes[j];
                let adv = adv_at(j);
                look_x += adv;
                if !(adv > 0.0 && look_x.is_finite()) {
                    return None;
                }
                if bj != b' ' {
                    word_max_x = word_max_x.max(look_x);
                }
                j += 1;
            }
            w_hi = w_hi.min(word_max_x);
            (s, px[s])
        } else {
            w_hi = w_hi.min(overflow_next_x);
            (k, cur_x)
        };
        let mut ws_start = bp_idx;
        while ws_start > line_start && bytes[ws_start - 1] == b' ' {
            ws_start -= 1;
        }
        if ws_start >= line_start + 2 {
            w_lo = w_lo.max(px[ws_start]);
        }
        let hanging = if ws_start < bp_idx { sum_ws_rev(ws_start, bp_idx) } else { 0.0 };
        width = width.max(bp_x - hanging);
        full_width = full_width.max(bp_x);
        lines = lines.saturating_add(1);
        on_break(line_start, bp_idx);
        line_start = bp_idx;
    }
    let (out_lo, out_hi) =
        if valid && avail >= w_lo && avail < w_hi { (w_lo, w_hi) } else { (f32::INFINITY, 0.0) };
    let height = advance_waiting_y(0.0, lines, line_h) as f32;
    Some(FixedWrapMetrics { height, widths: [width, full_width], lines, has_tab: false, w_lo: out_lo, w_hi: out_hi })
}

#[cfg(test)]
pub(super) fn measure_overflow_wrap_anywhere_with_breaks(
    fw: FixedWrapCfg,
    ascii: &AsciiLine,
    bytes: &[u8],
    pairs: Option<&AsciiPairCache>,
) -> Option<(FixedWrapMetrics, Vec<(usize, usize)>)> {
    if !(OVERFLOW_MIN_BYTES..=OVERFLOW_MAX_BYTES).contains(&bytes.len())
        || !overflow_cfg_ok(ascii, fw)
        || !printable(bytes)
    {
        return None;
    }
    let pair_table = pairs?.exact_table(ascii)?;
    let mut px = [0.0_f32; OVERFLOW_MAX_BYTES + 1];
    let mut breaks = Vec::new();
    let m = measure_overflow_inner(fw.max_width, ascii.height, bytes, pair_table, &mut px, |s, e| {
        breaks.push((s, e));
    })?;
    Some((m, breaks))
}

/// Borrowed monotonic row and break-group lookup into a stamp-verified prior [`FixedWrapCache`]
/// used by `key_paragraphs` when re-keying a partially cached waiting run.
pub(in crate::paragraphs) struct WrapCacheLookup<'a> {
    cache: &'a FixedWrapCache,
    cursor: &'a mut WrapCacheCursor,
    base_old: usize,
    base_new: usize,
}

impl<'a> WrapCacheLookup<'a> {
    #[inline]
    pub(in crate::paragraphs) fn new(cache: &'a FixedWrapCache, cursor: &'a mut WrapCacheCursor, base_old: usize, base_new: usize) -> Self {
        Self { cache, cursor, base_old, base_new }
    }

    /// Resolves a single tab-free row at new-document bytes `new_start..new_start + byte_len`
    /// without reading source bytes, staging the refreshed `[w_lo, w_hi)` interval (keeping
    /// existing break-groups) on a break-group hit.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::paragraphs) fn lookup_row(
        &mut self,
        new_start: usize,
        byte_len: usize,
        mw: f32,
        line_h: f32,
        plan: Option<BreakGroupPlan>,
        mono_sums: &mut MonoCellSums,
        stage: Option<&mut WrapStage>,
    ) -> Option<(u32, [f32; 2], bool)> {
        let old_start = self.base_old.checked_add(new_start.checked_sub(self.base_new)?)?;
        self.cursor.seek_row(self.cache, old_start);
        let (r_start, row) = self.cursor.current_row(self.cache)?;
        if r_start != old_start || row.byte_len() != byte_len || row.has_tab() {
            return None;
        }
        if row.hits(mw) {
            return Some((row.lines(), [row.width, row.full_width], row.has_letter()));
        }
        let words = self.cache.rows.row_groups(self.cursor.row_idx);
        let m = measure_break_groups(plan?, words, mw, line_h, mono_sums)?;
        record_group_hit();
        if let Some(ws) = stage {
            ws.push_row_keep_groups(new_start, byte_len, m, row.has_letter(), row.crlf());
        }
        Some((m.lines, m.widths, row.has_letter()))
    }

    /// Whether waiting-run re-keying can fold the `one_line_with_pairs` fit check and `fixed_wrap`
    /// measurement into one overflow-only `wrap_anywhere` pass when no break-group plan applies.
    #[inline]
    pub(in crate::paragraphs) fn can_overflow_first(
        edit: bool,
        ascii: &AsciiLine,
        fixed_wrap: Option<FixedWrapCfg>,
        max_width: Option<f32>,
    ) -> bool {
        !edit
            && fixed_wrap.is_some_and(|fw| {
                overflow_cfg_ok(ascii, fw)
                    && max_width.is_some_and(|w| w.to_bits() == fw.max_width.to_bits())
            })
    }

    /// Validates and classifies a `24..=128`-byte printable-ASCII `wrap_anywhere` row in one pass
    /// during waiting-run re-keying when no compact break-group plan applies and the pair table is
    /// warm. Returns `(fits_entry, Some(metrics))` only when the baseline `one_line` +
    /// `measure_for_keying` rules would classify the row as wrapped (so callers stage it only
    /// then), `(fits_entry, None)` for a single-line fit (including the `bound <= floor` shortcut),
    /// or `None` to fall back cleanly to the ordinary path.
    #[allow(clippy::type_complexity)]
    pub(in crate::paragraphs) fn measure_overflow_for_keying(
        fw: FixedWrapCfg,
        ascii: &AsciiLine,
        bytes: &[u8],
        floor: f32,
        pairs: Option<&AsciiPairCache>,
    ) -> Option<((f32, [f32; 2], u32, bool), Option<FixedWrapMetrics>)> {
        if !(OVERFLOW_MIN_BYTES..=OVERFLOW_MAX_BYTES).contains(&bytes.len())
            || !overflow_cfg_ok(ascii, fw)
        {
            return None;
        }
        let pairs = pairs?;
        let plan = ascii.shape_plan.as_ref()?;
        let mask = printable_ascii_mask(bytes)?;
        if !plan.table.can_shape(bytes, mask, true, true) {
            return None;
        }
        let mw = Some(fw.max_width);
        let bound = bytes.len() as f32 * ascii.widest;
        if bound <= floor && AsciiLine::fits_one_line(bound, mw) {
            return Some(((ascii.height, [floor, floor], 1, false), None));
        }
        let pair_table = pairs.exact_table(ascii)?;
        let mut px = [0.0_f32; OVERFLOW_MAX_BYTES + 1];
        let m = measure_overflow_inner(fw.max_width, ascii.height, bytes, pair_table, &mut px, |_, _| {})?;
        record_overflow_keying_hit();
        if m.lines == 1 && AsciiLine::fits_one_line(m.widths[1], mw) {
            Some(((ascii.height, [m.widths[1], m.widths[1]], 1, false), None))
        } else {
            Some(((m.height, m.widths, m.lines, true), Some(m)))
        }
    }

    #[cfg(test)]
    pub(in crate::paragraphs) fn take_overflow_scan_hits() -> usize {
        OVERFLOW_SCAN_HITS.with(|c| c.replace(0))
    }

    #[cfg(test)]
    pub(in crate::paragraphs) fn take_overflow_keying_hits() -> usize {
        OVERFLOW_KEYING_HITS.with(|c| c.replace(0))
    }
}

#[derive(Clone, Copy)]
struct SubRun {
    start: usize,
    end: usize,
    widths: [f32; 2],
    lines: u32,
    src_lines: u32,
    flow: Flow,
    fixed_wrap: bool,
}

#[allow(clippy::too_many_arguments)]
fn flush_subrun(
    g: SubRun,
    cache: &FixedWrapCache,
    cursor: &mut WrapCacheCursor,
    content: &str,
    line_h: f32,
    old_start: usize,
    new_run_start: usize,
    new_run_end: usize,
    old_lines: u32,
    old_key: u64,
    style_key: u64,
    digest_hits: &mut usize,
    rehashes: &mut usize,
    stage: &mut WrapStage,
    out: &mut Vec<Found>,
) -> bool {
    let key = if g.start == new_run_start && g.end == new_run_end && g.lines == old_lines {
        old_key
    } else {
        let g_old_start = old_start + (g.start - new_run_start);
        let g_old_end = old_start + (g.end - new_run_start);
        if let Some(pre) = cursor.find_run_digest(cache, g_old_start, g_old_end) {
            *digest_hits += 1;
            keying::finish_plain_run_key(pre, g.lines)
        } else {
            let Some(words) = content.get(g.start..g.end) else { return false };
            *rehashes += 1;
            let (k, pre) = keying::run_key_with_digest(words, g.start, g.end, style_key, g.flow, g.lines, &[], true);
            if g.src_lines >= 2 && g.flow != Flow::Rtl && let Some(pre) = pre {
                stage.push_run(g.start, g.end, pre);
            }
            k
        }
    };
    let height = advance_waiting_y(0.0, g.lines, line_h) as f32;
    out.push((
        g.start,
        g.end,
        g.flow,
        key,
        Box::default(),
        Some(keying::FoundRun { height, widths: g.widths, lines: g.lines, fixed_wrap: g.fixed_wrap }),
    ));
    true
}

/// Re-breaks one retained span-free `fixed_wrap` waiting run `old_start..old_end` (shifted by
/// `delta` in `content`) using cached per-row `[w_lo, w_hi)` intervals and run-key digests.
///
/// Returns `true` on complete coverage (appending the resulting `Found` subruns to `out`);
/// returns `false` fail-closed (rolling back `out`, `stage`, and `cursor`) so the caller falls
/// back to `key_paragraphs`.
#[allow(clippy::too_many_arguments)]
pub(in crate::paragraphs) fn try_rebreak_fixed_wrap_run(
    cache: &FixedWrapCache,
    stamp: &WrapCacheStamp,
    cursor: &mut WrapCacheCursor,
    ascii: &AsciiLine,
    fw: FixedWrapCfg,
    content: &str,
    old_start: usize,
    old_end: usize,
    delta: isize,
    old_lines: u32,
    old_key: u64,
    start_flow: Flow,
    forced: Option<Flow>,
    style_key: u64,
    pairs: Option<&AsciiPairCache>,
    stage: &mut WrapStage,
    out: &mut Vec<Found>,
) -> bool {
    if cache.stamp != *stamp || old_start >= old_end || forced == Some(Flow::Rtl) || start_flow == Flow::Rtl {
        return false;
    }
    let (Some(new_run_start), Some(new_run_end)) = (old_start.checked_add_signed(delta), old_end.checked_add_signed(delta)) else {
        return false;
    };
    if new_run_end > content.len() {
        return false;
    }
    let (out_mark, stage_mark, saved_cursor) = (out.len(), stage.mark(), *cursor);
    let rollback = |out: &mut Vec<Found>, stage: &mut WrapStage, cursor: &mut WrapCacheCursor| -> bool {
        out.truncate(out_mark);
        stage.rollback(stage_mark);
        *cursor = saved_cursor;
        false
    };
    let mw = fw.max_width;
    let group_plan = BreakGroupPlan::from_ascii_cfg(ascii, fw);
    let mut mono_sums = MonoCellSums::default();
    let (mut hits, mut misses, mut group_hits, mut digest_hits, mut rehashes) = (0usize, 0usize, 0usize, 0usize, 0usize);
    let overflow_ok = overflow_cfg_ok(ascii, fw) && pairs.is_some();
    let mut overflow_pair_table: Option<&AsciiPairTable> = None;
    let mut overflow_px = [0.0_f32; OVERFLOW_MAX_BYTES + 1];
    let mut overflow_hits = 0usize;
    let mut cur_run: Option<SubRun> = None;
    let mut last_flow = start_flow;
    let mut expect = old_start;
    cursor.seek_row(cache, old_start);
    while expect < old_end {
        let Some((r_start, row)) = cursor.current_row(cache) else { return rollback(out, stage, cursor); };
        if r_start != expect { return rollback(out, stage, cursor); }
        let byte_len = row.byte_len();
        let Some(r_end) = r_start.checked_add(byte_len) else { return rollback(out, stage, cursor); };
        if r_end > old_end { return rollback(out, stage, cursor); }
        let flow = forced.or_else(|| row.has_letter().then_some(Flow::Ltr)).unwrap_or(last_flow);
        if flow == Flow::Rtl { return rollback(out, stage, cursor); }
        last_flow = flow;
        let new_a = new_run_start + (r_start - old_start);
        let new_b = new_a + byte_len;
        let (vlines, widths) = if row.hits(mw) {
            hits += 1;
            (row.lines(), [row.width, row.full_width])
        } else {
            misses += 1;
            let gw = if row.has_tab() { &[] } else { cache.rows.row_groups(cursor.row_idx) };
            if let Some(plan) = group_plan
                && let Some(m) = measure_break_groups(plan, gw, mw, ascii.height, &mut mono_sums)
            {
                group_hits += 1;
                stage.push_row_keep_groups(new_a, byte_len, m, row.has_letter(), row.crlf());
                (m.lines, m.widths)
            } else {
                if row.has_tab() && !fw.proportional && fw.mono_style && fw.tab_columns > 1 && ascii.has_letter_spacing {
                    return rollback(out, stage, cursor);
                }
                let Some(words) = content.get(new_a..new_b) else { return rollback(out, stage, cursor); };
                let bytes = words.as_bytes();
                if let Some(p) = pairs { p.add_scan_bytes(byte_len); }
                let overflow_m = if overflow_ok
                    && !row.has_tab()
                    && (OVERFLOW_MIN_BYTES..=OVERFLOW_MAX_BYTES).contains(&byte_len)
                    && printable(bytes)
                {
                    if overflow_pair_table.is_none() {
                        overflow_pair_table = pairs.and_then(|c| c.exact_table(ascii));
                    }
                    overflow_pair_table.and_then(|t| {
                        measure_overflow_inner(mw, ascii.height, bytes, t, &mut overflow_px, |_, _| {})
                    })
                } else {
                    None
                };
                let m = if let Some(m) = overflow_m {
                    overflow_hits += 1;
                    m
                } else {
                    fw.measure_validated_bytes(ascii, bytes, row.has_tab(), pairs)
                };
                if gw.is_empty() {
                    stage.push_row(new_a, byte_len, m, row.has_letter(), row.crlf());
                } else {
                    stage.push_row_keep_groups(new_a, byte_len, m, row.has_letter(), row.crlf());
                }
                (m.lines, m.widths)
            }
        };
        let floor = cur_run.filter(|g| !g.fixed_wrap).map_or(0.0_f32, |g| g.widths[0]);
        let (row_w, wrapped) = if vlines == 1 && !row.has_tab() {
            let bound = byte_len as f32 * ascii.widest;
            if bound <= floor && AsciiLine::fits_one_line(bound, Some(mw)) {
                ([floor, floor], false)
            } else if AsciiLine::fits_one_line(widths[1], Some(mw)) {
                ([widths[1], widths[1]], false)
            } else {
                (widths, true)
            }
        } else {
            (widths, true)
        };
        if let Some(g) = cur_run && g.fixed_wrap != wrapped {
            cur_run = None;
            if !flush_subrun(g, cache, cursor, content, ascii.height, old_start, new_run_start, new_run_end, old_lines, old_key, style_key, &mut digest_hits, &mut rehashes, stage, out) {
                return rollback(out, stage, cursor);
            }
        }
        match &mut cur_run {
            Some(g) => {
                g.end = new_b;
                g.widths = [g.widths[0].max(row_w[0]), g.widths[1].max(row_w[1])];
                g.lines = g.lines.saturating_add(vlines);
                g.src_lines += 1;
                g.flow = flow;
                g.fixed_wrap |= wrapped;
            }
            None => {
                cur_run = Some(SubRun { start: new_a, end: new_b, widths: row_w, lines: vlines, src_lines: 1, flow, fixed_wrap: wrapped });
            }
        }
        if cur_run.is_some_and(|g| g.src_lines as usize >= RUN_LINES)
            && let Some(g) = cur_run.take()
            && !flush_subrun(g, cache, cursor, content, ascii.height, old_start, new_run_start, new_run_end, old_lines, old_key, style_key, &mut digest_hits, &mut rehashes, stage, out)
        {
            return rollback(out, stage, cursor);
        }
        cursor.row_idx += 1;
        if r_end == old_end {
            expect = old_end;
            break;
        }
        expect = r_end + row.sep_len();
        if expect >= old_end { return rollback(out, stage, cursor); }
    }
    if expect != old_end { return rollback(out, stage, cursor); }
    if let Some(g) = cur_run.take()
        && !flush_subrun(g, cache, cursor, content, ascii.height, old_start, new_run_start, new_run_end, old_lines, old_key, style_key, &mut digest_hits, &mut rehashes, stage, out)
    {
        return rollback(out, stage, cursor);
    }
    record_rebreak_counters(hits, misses, group_hits, digest_hits, rehashes);
    record_overflow_scan_hits(overflow_hits);
    true
}
