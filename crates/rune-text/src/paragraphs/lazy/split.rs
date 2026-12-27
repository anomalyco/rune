//! Splitting packed waiting ASCII runs around the visible row band during lazy fill.

use super::super::*;
use super::{BreakGroupPlan, FixedWrapCfg, WrapCacheStamp, WrapStage, advance_waiting_y};

/// How many lines a fill takes out of a run at once, at least: those it shapes next and the rows
/// around them. The rest stay runs, so the frames after a long paste hold a few records, not one
/// per line.
const SPLIT_LINES: usize = 64;

#[derive(Clone, Copy)]
enum SplitTarget {
    Rows(f32, f32),
    Bytes(usize, usize, usize),
}

/// Maps document byte range `lo..hi` inside `run_bytes` (starting at `r_start`, `n` source lines)
/// to the enclosing `a..b` source-line range (`0 <= a < b <= n`), matching
/// `partition_point_start_byte_le`.
fn byte_range_lines(run_bytes: &[u8], r_start: usize, n: usize, lo: usize, hi: usize) -> (usize, usize) {
    let (mut a, mut b, mut line_idx, mut pos) = (0usize, n, 0usize, 0usize);
    while let Some(rel) = run_bytes[pos..].iter().position(|&c| c == b'\n') {
        let next_start = r_start + pos + rel + 1;
        line_idx += 1;
        if next_start <= lo {
            a = line_idx;
        }
        if next_start > hi {
            b = line_idx;
            break;
        }
        pos += rel + 1;
    }
    if b <= a {
        b = (a + 1).min(n);
    }
    (a, b)
}

/// Run `k` taken apart where `rows` meet it, or at its end nearest them: its lines there as
/// waiting paragraphs of their own, keyed as `key_paragraphs` keys a line, between the runs its
/// lines before and after them stay, each as wide as its widest line.
#[allow(clippy::too_many_arguments)]
pub(super) fn split_run(
    lazy: &Lazy,
    max_width: Option<f32>,
    align: Alignment,
    hanging: HangingIndent,
    paragraphs: &[Paragraph],
    k: usize,
    sh: types::ShiftDelta,
    rows: (f32, f32),
    shaped_epoch: u64,
    family_features_hash: u64,
    lazy_unique: bool,
) -> Vec<Paragraph> {
    split_run_with(lazy, max_width, align, hanging, paragraphs, k, sh, SplitTarget::Rows(rows.0, rows.1), shaped_epoch, family_features_hash, lazy_unique)
}

/// Returns a cloned [`ParagraphLayout`] (never mutating `laid`) with packed waiting run `k` split
/// into untouched packed waiting prefix/suffix runs around the source lines covering `lo..hi`.
/// Returns `None` if `k` is not a packed waiting run, no split occurs, or the unpacked slice
/// exceeds `max_lines`.
pub(in crate::paragraphs) fn split_waiting_run_in_layout(
    laid: &ParagraphLayout,
    k: usize,
    lo: usize,
    hi: usize,
    max_lines: usize,
    family_features_hash: u64,
) -> Option<ParagraphLayout> {
    let lazy = laid.lazy.as_deref()?;
    let r = laid.paragraphs.get(k)?;
    if r.is_shaped() || !r.is_run() {
        return None;
    }
    let keyed = laid.keyed.as_ref()?;
    let sh = keyed.shifts.delta_at(k);
    let lines = split_run_with(
        lazy,
        laid.max_width,
        laid.align,
        laid.hanging_indent,
        &laid.paragraphs,
        k,
        sh,
        SplitTarget::Bytes(lo, hi, max_lines),
        laid.shaped_epoch.get(),
        family_features_hash,
        false,
    );
    let added = lines.len();
    if added <= 1 || lines.iter().map(|q| q.lines).fold(0u32, u32::saturating_add) != r.lines {
        return None;
    }
    let old_para_len = laid.paragraphs.len();
    let old_widths = r.widths;
    let mut paragraphs = (*laid.paragraphs).clone();
    let mut shifts = keyed.shifts.clone();
    let mut w_top2 = Some(keyed.width_top2);
    let mut fw_top2 = Some(keyed.full_width_top2);
    super::update_top2_for_replace(&mut w_top2, old_widths[0], lines.iter().map(|q| q.widths[0]));
    super::update_top2_for_replace(&mut fw_top2, old_widths[1], lines.iter().map(|q| q.widths[1]));
    types::reserve_paragraph_growth(&mut paragraphs, added - 1);
    paragraphs.splice(k..k + 1, lines);
    shifts.splice_or_materialize(&mut paragraphs, old_para_len, k, k + 1, added, types::ShiftDelta::ZERO);
    let (w_top2, fw_top2) = match (w_top2, fw_top2) {
        (Some(w), Some(fw)) => (w, fw),
        (w_opt, fw_opt) => {
            let (sw, sfw) = types::Top2Width::scan_paragraphs(&paragraphs);
            (w_opt.unwrap_or(sw), fw_opt.unwrap_or(sfw))
        }
    };
    let new_id = types::ParagraphLayoutId::next();
    let mut next = laid.clone();
    next.id = new_id;
    next.paragraphs = std::rc::Rc::new(paragraphs);
    let delta = added - 1;
    let exact_int_y = keyed.exact_int_y && lazy.ascii.height.fract() == 0.0 && laid.height < 16_777_216.0;
    if let Some(nk) = next.keyed.as_mut() {
        nk.set_metrics(w_top2, fw_top2, exact_int_y);
        nk.set_shifts(shifts);
    }
    if let Some(mut nl) = next.lazy.take() {
        if nl.waiting_stats.0 == laid.id || nl.cost_stats.0 == laid.id {
            let nl_mut = std::rc::Rc::make_mut(&mut nl);
            if nl_mut.waiting_stats.0 == laid.id {
                nl_mut.waiting_stats = (new_id, nl_mut.waiting_stats.1.saturating_add(delta));
            }
            if nl_mut.cost_stats.0 == laid.id {
                nl_mut.cost_stats.0 = new_id;
            }
        }
        next.lazy = Some(nl);
    }
    next.width = w_top2.max;
    next.full_width = fw_top2.max;
    Some(next)
}

#[allow(clippy::too_many_arguments)]
fn split_run_with(
    lazy: &Lazy,
    max_width: Option<f32>,
    align: Alignment,
    hanging: HangingIndent,
    paragraphs: &[Paragraph],
    k: usize,
    sh: types::ShiftDelta,
    target: SplitTarget,
    shaped_epoch: u64,
    family_features_hash: u64,
    lazy_unique: bool,
) -> Vec<Paragraph> {
    let r = &paragraphs[k];
    if r.is_fixed_wrap()
        && let Some(cfg) = FixedWrapCfg::from_lazy(lazy, max_width, align, hanging)
    {
        return split_fixed_wrap_run_with(lazy, cfg, r, sh, target, shaped_epoch, family_features_hash, lazy_unique);
    }
    let (r_start, r_end, r_y, mut line_offset) = r.resolved_coords(sh);
    let run_slice = lazy.content.slice(r_start..r_end);
    let run_str: &str = &run_slice;
    let src_n = keying::count_newlines(run_str.as_bytes()) + 1;
    let (n, vis_n, h) = (src_n.max(1), (r.lines as usize).max(1), lazy.ascii.height);
    let base_y = f64::from(r_y) + f64::from(r.y_frac);
    let (a, b) = match target {
        SplitTarget::Rows(r0, r1) => {
            if vis_n > n {
                // Wrapped run without fixed-wrap config: unpack every actual source line so none drop.
                (0, n)
            } else {
                let pick = |y: f32| ((f64::from(y) - base_y) / f64::from(h)).floor().clamp(0.0, n as f64) as usize;
                let (top, bottom) = (pick(r0), (pick(r1) + 1).min(n));
                let room = SPLIT_LINES.saturating_sub(bottom.saturating_sub(top)).div_ceil(2);
                let a = top.saturating_sub(room).min(n.saturating_sub(SPLIT_LINES));
                (a, (bottom + room).max(a + SPLIT_LINES).min(n))
            }
        }
        SplitTarget::Bytes(lo, hi, max_lines) => {
            let (a, b) = if vis_n > n { (0, n) } else { byte_range_lines(run_str.as_bytes(), r_start, n, lo, hi) };
            if b - a > max_lines {
                return Vec::new();
            }
            (a, b)
        }
    };
    let mut out = Vec::with_capacity(b - a + 2);
    let mut flow = k.checked_sub(1).map_or(lazy.start_flow, |i| paragraphs[i].flow());
    let mut y = base_y;
    // The run gathered before `a` or after `b`: its first byte, its lines and its widest line's width.
    let mut run: Option<(usize, u32, f32)> = None;
    let mut at = r_start;
    for (j, raw) in run_str.split('\n').enumerate() {
        let raw_len = raw.len();
        let words = if at + raw_len < r_end { raw.strip_suffix('\r').unwrap_or(raw) } else { raw };
        let (s, e) = (at, at + words.len());
        at += raw_len + 1;
        // Printable ASCII, as every line of a run is: its letters are its strong characters.
        flow = lazy.forced.or_else(|| words.bytes().any(|c| c.is_ascii_alphabetic() || c == 0xC3).then_some(Flow::Ltr)).unwrap_or(flow);
        if j < a || j >= b {
            let floor = run.map_or(0.0, |g| g.2);
            let w = lazy.ascii.one_line_with_pairs_dir(words, max_width, floor, true, None, false, flow == Flow::Ltr).or_else(|| super::one_line_latin1(&lazy.ascii, words, max_width)).map_or(floor, |(_, w)| w);
            let (start, lines, widest) = run.map_or((s, 1, w), |(start, lines, widest)| (start, lines + 1, widest.max(w)));
            run = Some((start, lines, widest));
            if j + 1 == a || j + 1 == n {
                run = None;
                let key = keying::run_key_words(&run_str[start - r_start..e - r_start], start, e, lazy.style_key, flow, lines, &lazy.spans, lazy.disjoint_spans);
                let height = (f64::from(lines) * f64::from(h)) as f32;
                out.push(Paragraph::waiting_record(start, e, y, height, widest, key, None, r.layout.clone(), lines, line_offset, flow, true));
                line_offset = line_offset.saturating_add(lines);
                y = advance_waiting_y(y, lines, h);
            }
            continue;
        }
        let key = keying::plain_paragraph_key(words, s, e, lazy.style_key, flow, &lazy.spans, lazy.disjoint_spans);
        let (height, w) = lazy.ascii.one_line_with_pairs_dir(words, max_width, 0.0, true, None, false, flow == Flow::Ltr).or_else(|| super::one_line_latin1(&lazy.ascii, words, max_width)).unwrap_or((h, 0.0));
        out.push(Paragraph::waiting_record(s, e, y, height, w, key, None, r.layout.clone(), 1, line_offset, flow, false));
        line_offset = line_offset.saturating_add(1);
        y += f64::from(height);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn split_fixed_wrap_run_with(
    lazy: &Lazy,
    cfg: FixedWrapCfg,
    r: &Paragraph,
    sh: types::ShiftDelta,
    target: SplitTarget,
    shaped_epoch: u64,
    family_features_hash: u64,
    lazy_unique: bool,
) -> Vec<Paragraph> {
    let (r_start, r_end, r_y, mut line_offset) = r.resolved_coords(sh);
    let h = lazy.ascii.height;
    let total_vis = (r.lines as usize).max(1);
    let base_y = f64::from(r_y) + f64::from(r.y_frac);
    let run_slice = lazy.content.slice(r_start..r_end);
    let run_str: &str = &run_slice;
    let stamp = WrapCacheStamp::from_ascii_cfg(lazy.content.len(), lazy.style_key, shaped_epoch, family_features_hash, &lazy.ascii, cfg);
    let group_plan = BreakGroupPlan::from_ascii_cfg(&lazy.ascii, cfg);
    // `(start, end, widths, vlines, wrapped, vis_start)` for each source line (`<= RUN_LINES`).
    let mut src: Vec<(usize, usize, [f32; 2], u32, bool, usize)> = Vec::new();
    let used_cache = lazy.wrap_cache.as_ref().is_some_and(|wc| {
        wc.try_borrow().is_ok_and(|c| c.matches_stamp(&stamp) && c.collect_run_rows(r_start, r_end, cfg.max_width, group_plan, &mut src))
    });
    if !used_cache {
        src.clear();
        let (mut at, mut vis) = (r_start, 0usize);
        for raw in run_str.split('\n') {
            let raw_len = raw.len();
            let words = if at + raw_len < r_end { raw.strip_suffix('\r').unwrap_or(raw) } else { raw };
            let (s, e) = (at, at + words.len());
            at += raw_len + 1;
            let (widths, vlines, wrapped) = if let Some((_, w)) = lazy.ascii.one_line(words, Some(cfg.max_width), 0.0, false).or_else(|| super::one_line_latin1(&lazy.ascii, words, Some(cfg.max_width))) {
                ([w, w], 1u32, false)
            } else if let Some(m) = cfg
                .measure_line(&lazy.ascii, words, true)
                .or_else(|| super::measure_latin1_line(cfg, &lazy.ascii, words))
                .or_else(|| cfg.measure_bounded_line(&lazy.ascii, words, None))
            {
                (m.widths, m.lines, true)
            } else {
                ([0.0, 0.0], 1u32, false)
            };
            src.push((s, e, widths, vlines, wrapped, vis));
            vis += vlines as usize;
        }
    }
    let n = src.len();
    if n == 0 {
        return Vec::new();
    }
    let (a, b) = match target {
        SplitTarget::Rows(r0, r1) => {
            let pick = |y: f32| ((f64::from(y) - base_y) / f64::from(h)).floor().clamp(0.0, total_vis as f64) as usize;
            let (vis_top, vis_bot) = (pick(r0), (pick(r1) + 1).min(total_vis));
            let top = src.partition_point(|&(_, _, _, vl, _, vs)| vs + vl as usize <= vis_top).min(n);
            let bottom = src.partition_point(|&(_, _, _, _, _, vs)| vs < vis_bot).min(n);
            let room = SPLIT_LINES.saturating_sub(bottom.saturating_sub(top)).div_ceil(2);
            let a = top.saturating_sub(room).min(n.saturating_sub(SPLIT_LINES));
            (a, (bottom + room).max(a + SPLIT_LINES).min(n))
        }
        SplitTarget::Bytes(lo, hi, max_lines) => {
            let a = src.partition_point(|&(s, ..)| s <= lo).saturating_sub(1);
            let b = src.partition_point(|&(s, ..)| s <= hi).max(a + 1).min(n);
            let mid_vlines: usize = src[a..b].iter().map(|&(_, _, _, vl, _, _)| vl as usize).sum();
            if b - a > max_lines || mid_vlines > max_lines {
                return Vec::new();
            }
            (a, b)
        }
    };
    let mut out = Vec::with_capacity(b - a + 2);
    let mut stage = WrapStage::for_existing(lazy.wrap_cache.as_ref(), Some(&stamp));
    let mut y = base_y;
    let push_subrun = |out: &mut Vec<Paragraph>, slice: &[(usize, usize, [f32; 2], u32, bool, usize)], y: &mut f64, line_offset: &mut u32, stage: &mut WrapStage| {
        let mut idx = 0usize;
        while idx < slice.len() {
            let wrapped = slice[idx].4;
            let mut end_idx = idx + 1;
            while end_idx < slice.len() && slice[end_idx].4 == wrapped {
                end_idx += 1;
            }
            let chunk = &slice[idx..end_idx];
            let (start, end) = (chunk[0].0, chunk[chunk.len() - 1].1);
            let (mut widths, mut lines) = ([0.0f32; 2], 0u32);
            for &(_, _, w, vl, _, _) in chunk {
                widths = [widths[0].max(w[0]), widths[1].max(w[1])];
                lines = lines.saturating_add(vl);
            }
            let (key, pre) = if (wrapped || used_cache) && chunk.len() >= 2 && lazy.spans.is_empty() {
                if let Some(pre) = lazy.wrap_cache.as_ref().and_then(|wc| wc.try_borrow().ok()?.lookup_run_digest(&stamp, start, end)) {
                    (keying::finish_plain_run_key(pre, lines), None)
                } else {
                    keying::run_key_with_digest(&run_str[start - r_start..end - r_start], start, end, lazy.style_key, Flow::Ltr, lines, &lazy.spans, lazy.disjoint_spans)
                }
            } else {
                (keying::run_key_words(&run_str[start - r_start..end - r_start], start, end, lazy.style_key, Flow::Ltr, lines, &lazy.spans, lazy.disjoint_spans), None)
            };
            if let Some(pre) = pre {
                stage.push_run(start, end, pre);
            }
            let height = advance_waiting_y(0.0, lines, h) as f32;
            out.push(Paragraph::waiting_record(start, end, *y, height, widths[0], key, None, r.layout.clone(), lines, *line_offset, Flow::Ltr, true).with_waiting_meta(widths[1], wrapped));
            *line_offset = line_offset.saturating_add(lines);
            *y = advance_waiting_y(*y, lines, h);
            idx = end_idx;
        }
    };
    push_subrun(&mut out, &src[..a], &mut y, &mut line_offset, &mut stage);
    for &(s, e, widths, vlines, wrapped, _) in &src[a..b] {
        let words = &run_str[s - r_start..e - r_start];
        let key = keying::plain_paragraph_key(words, s, e, lazy.style_key, Flow::Ltr, &lazy.spans, lazy.disjoint_spans);
        let height = advance_waiting_y(0.0, vlines, h) as f32;
        out.push(Paragraph::waiting_record(s, e, y, height, widths[0], key, None, r.layout.clone(), vlines, line_offset, Flow::Ltr, false).with_waiting_meta(widths[1], wrapped));
        line_offset = line_offset.saturating_add(vlines);
        y = advance_waiting_y(y, vlines, h);
    }
    push_subrun(&mut out, &src[b..], &mut y, &mut line_offset, &mut stage);
    if lazy_unique
        && !stage.is_empty()
        && let Some(wc) = lazy.wrap_cache.as_ref()
        && std::rc::Rc::strong_count(wc) == 1
        && std::rc::Rc::weak_count(wc) == 0
        && let Ok(mut c) = wc.try_borrow_mut()
        && c.matches_stamp(&stamp)
    {
        c.merge_staged(stage);
    }
    out
}