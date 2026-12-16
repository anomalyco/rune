//! Cached per-row re-breaking for retained span-free `fixed_wrap` waiting runs.

#![forbid(unsafe_code)]

#[cfg(test)]
use std::cell::Cell;

use super::super::super::{Flow, Found, RUN_LINES, keying};
use super::super::{AsciiLine, AsciiPairCache, FixedWrapCfg, advance_waiting_y};
use super::{FixedWrapCache, WrapCacheCursor, WrapCacheStamp, WrapStage};

#[cfg(test)]
thread_local! {
    static WRAP_CACHE_ROW_HITS: Cell<usize> = const { Cell::new(0) };
    static WRAP_CACHE_ROW_MISSES: Cell<usize> = const { Cell::new(0) };
    static WRAP_CACHE_RUN_DIGEST_HITS: Cell<usize> = const { Cell::new(0) };
    static WRAP_CACHE_RUN_REHASHES: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_wrap_cache_row_hits() -> usize {
    WRAP_CACHE_ROW_HITS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_wrap_cache_row_misses() -> usize {
    WRAP_CACHE_ROW_MISSES.with(|c| c.replace(0))
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_wrap_cache_run_digest_hits() -> usize {
    WRAP_CACHE_RUN_DIGEST_HITS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_wrap_cache_run_rehashes() -> usize {
    WRAP_CACHE_RUN_REHASHES.with(|c| c.replace(0))
}

#[inline]
fn record_rebreak_counters(_hits: usize, _misses: usize, _digest_hits: usize, _rehashes: usize) {
    #[cfg(test)]
    {
        if _hits != 0 { WRAP_CACHE_ROW_HITS.with(|c| c.set(c.get().saturating_add(_hits))); }
        if _misses != 0 { WRAP_CACHE_ROW_MISSES.with(|c| c.set(c.get().saturating_add(_misses))); }
        if _digest_hits != 0 { WRAP_CACHE_RUN_DIGEST_HITS.with(|c| c.set(c.get().saturating_add(_digest_hits))); }
        if _rehashes != 0 { WRAP_CACHE_RUN_REHASHES.with(|c| c.set(c.get().saturating_add(_rehashes))); }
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
            if g.fixed_wrap && g.src_lines >= 2 && let Some(pre) = pre {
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
    let (out_mark, row_mark, run_mark, saved_cursor) = (out.len(), stage.rows.len(), stage.runs.len(), *cursor);
    let rollback = |out: &mut Vec<Found>, stage: &mut WrapStage, cursor: &mut WrapCacheCursor| -> bool {
        out.truncate(out_mark);
        stage.rows.truncate(row_mark);
        stage.runs.truncate(run_mark);
        *cursor = saved_cursor;
        false
    };
    let mw = fw.max_width;
    let (mut hits, mut misses, mut digest_hits, mut rehashes) = (0usize, 0usize, 0usize, 0usize);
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
            if row.has_tab() && !fw.proportional && fw.mono_style && fw.tab_columns > 1 && ascii.has_letter_spacing {
                return rollback(out, stage, cursor);
            }
            let Some(words) = content.get(new_a..new_b) else { return rollback(out, stage, cursor); };
            if let Some(p) = pairs { p.add_scan_bytes(byte_len); }
            let m = fw.measure_validated_bytes(ascii, words.as_bytes(), row.has_tab(), pairs);
            stage.push_row(new_a, byte_len, m, row.has_letter(), row.crlf());
            (m.lines, m.widths)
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
    record_rebreak_counters(hits, misses, digest_hits, rehashes);
    true
}
