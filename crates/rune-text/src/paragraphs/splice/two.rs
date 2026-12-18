//! Two-edit verification and O(dirty) dual-splice helper for [`TextSystem`].
//!
//! When two chained single-range edits land on the same `TextEdit` before layout runs (for
//! example, typing in the middle of a long document while `on_input_change` updates a status
//! marker on the first line), `EditHint` carries both `prev_edit` and `last_edit`. Strictly
//! separated edits (`t1 < h2`) are applied back-to-back through [`TextSystem::try_splice_paragraphs`]
//! without copying an intermediate document string, scanning the untouched middle, or invalidating
//! the untouched middle of `FixedWrapCache`.

use super::super::keying::EditSplice;
use super::super::*;
use super::classify::{
    can_classify_eager_splice, can_splice_waiting_old_mid, eager_edit_newline_cap,
    maybe_split_large_waiting_for_edit,
};
use std::rc::Rc;

use super::SpliceOutcome;

#[cfg(test)]
thread_local! {
    static TWO_SPLICE_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn note_two_splice_hit() {
    #[cfg(test)]
    TWO_SPLICE_HITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_two_splice_hits() -> usize {
    TWO_SPLICE_HITS.with(|c| c.replace(0))
}

/// Controls how [`TextSystem::try_splice_paragraphs`] validates and updates `LazyContent` and
/// records the resulting logical document length.
pub(in crate::paragraphs) enum SpliceLazyOverride {
    /// Standard single-splice path: verify `LazyContent` against `spec.content`.
    Check,
    /// First step of a dual splice: `0` is the intermediate document length (`old_len + delta1`);
    /// existing `LazyContent` is carried forward unchanged for the second step to replace.
    Intermediate(usize),
    /// Second step of a dual splice: install the `LazyContent` already verified and built by
    /// `LazyContent::splice_checked_two`.
    Preverified(Option<lazy::LazyContent>),
}

/// Two non-overlapping edits normalized into ascending `prev` (`D0`) byte order.
#[derive(Clone, Copy)]
struct DisjointPair {
    a1: usize,
    r1: usize,
    i1: usize,
    a2: usize,
    r2: usize,
    i2: usize,
}

fn check_single_splice(
    prev_len: usize,
    next_len: usize,
    ed: EditSplice,
) -> Option<(usize, usize, usize, usize)> {
    let (at, rem, ins) = (ed.at as usize, ed.removed as usize, ed.inserted as usize);
    let after_rem = at.checked_add(rem)?;
    let after_ins = at.checked_add(ins)?;
    if after_rem > prev_len || after_ins > next_len || prev_len - rem + ins != next_len {
        return None;
    }
    Some((at, rem, ins, prev_len - after_rem))
}

/// Verifies either a direct 1-edit splice or a chained 2-edit envelope from `(prev_rev, prev_hash)`
/// to `(h.rev, h.text_hash)`, returning unchanged `(prefix, suffix)` byte counts.
pub(in crate::paragraphs) fn verified_edit_bounds(
    prev_rev: u64,
    prev_hash: u64,
    prev_base_len: usize,
    h: EditHint,
    curr_base_len: usize,
    content: &str,
) -> Option<(usize, usize)> {
    let ed = h.last_edit?;
    if ed.prev_rev == prev_rev
        && ed.new_rev == h.rev
        && ed.prev_hash == prev_hash
        && ed.new_hash == h.text_hash
    {
        let (at, _rem, ins, suf) = check_single_splice(prev_base_len, curr_base_len, ed)?;
        if h.preedit.is_none()
            && (!content.is_char_boundary(at) || !content.is_char_boundary(at + ins))
        {
            return None;
        }
        return Some((at, suf));
    }
    let e1 = h.prev_edit?;
    if e1.prev_rev != prev_rev
        || e1.new_rev != ed.prev_rev
        || ed.new_rev != h.rev
        || e1.prev_hash != prev_hash
        || e1.new_hash != ed.prev_hash
        || ed.new_hash != h.text_hash
    {
        return None;
    }
    let (a1, r1, i1) = (e1.at as usize, e1.removed as usize, e1.inserted as usize);
    if a1.checked_add(r1)? > prev_base_len {
        return None;
    }
    let d1_len = prev_base_len.checked_sub(r1)?.checked_add(i1)?;
    let suf1 = prev_base_len - (a1 + r1);
    let (a2, _r2, _i2, suf2) = check_single_splice(d1_len, curr_base_len, ed)?;
    let pre = a1.min(a2);
    let suf = suf1.min(suf2);
    if h.preedit.is_none()
        && (!content.is_char_boundary(pre)
            || !content.is_char_boundary(curr_base_len.checked_sub(suf)?))
    {
        return None;
    }
    Some((pre, suf))
}

fn resolve_disjoint_two_edits(
    prev_rev: u64,
    prev_hash: u64,
    old_len: usize,
    h: EditHint,
    content: &str,
) -> Option<DisjointPair> {
    let (e1, e2) = (h.prev_edit?, h.last_edit?);
    if e1.prev_rev != prev_rev
        || e1.new_rev != e2.prev_rev
        || e2.new_rev != h.rev
        || e1.prev_hash != prev_hash
        || e1.new_hash != e2.prev_hash
        || e2.new_hash != h.text_hash
    {
        return None;
    }
    let new_len = content.len();
    let (at1, rem1, ins1) = (e1.at as usize, e1.removed as usize, e1.inserted as usize);
    if at1.checked_add(rem1)? > old_len {
        return None;
    }
    let d1_len = old_len.checked_sub(rem1)?.checked_add(ins1)?;
    let (at2, rem2, ins2, _suf2) = check_single_splice(d1_len, new_len, e2)?;
    let pair = if at2 >= at1.checked_add(ins1)? {
        DisjointPair {
            a1: at1,
            r1: rem1,
            i1: ins1,
            a2: at2.checked_sub(ins1)?.checked_add(rem1)?,
            r2: rem2,
            i2: ins2,
        }
    } else if at2.checked_add(rem2)? <= at1 {
        DisjointPair {
            a1: at2,
            r1: rem2,
            i1: ins2,
            a2: at1,
            r2: rem1,
            i2: ins1,
        }
    } else {
        return None;
    };
    let delta1 = isize::try_from(pair.i1)
        .ok()?
        .checked_sub(isize::try_from(pair.r1).ok()?)?;
    let n1_end = pair.a1.checked_add(pair.i1)?;
    let n2_start = pair.a2.checked_add_signed(delta1)?;
    let n2_end = n2_start.checked_add(pair.i2)?;
    if pair.a1.checked_add(pair.r1)? > pair.a2
        || pair.a2.checked_add(pair.r2)? > old_len
        || n2_end > new_len
        || old_len - (pair.a2 + pair.r2) != new_len - n2_end
        || !content.is_char_boundary(pair.a1)
        || !content.is_char_boundary(n1_end)
        || !content.is_char_boundary(n2_start)
        || !content.is_char_boundary(n2_end)
    {
        return None;
    }
    Some(pair)
}

fn dirty_end_flow(slice: &str, head_flow: Flow, forced: Option<Flow>) -> Flow {
    if let Some(f) = forced {
        return f;
    }
    let bytes = slice.as_bytes();
    let mut flow = head_flow;
    let mut pos = 0usize;
    loop {
        let rel_nl = bytes[pos..].iter().position(|&b| b == b'\n');
        let raw_end = rel_nl.map_or(bytes.len(), |r| pos + r);
        let line_end = if raw_end > pos && bytes[raw_end - 1] == b'\r' {
            raw_end - 1
        } else {
            raw_end
        };
        if let Some(f) = flow_of(&slice[pos..line_end], &[]) {
            flow = f;
        }
        match rel_nl {
            Some(_) => pos = raw_end + 1,
            None => return flow,
        }
    }
}

struct TwoSpan {
    h1: usize,
    t1: usize,
    h2: usize,
    t2: usize,
    at1: usize,
    t1_old: usize,
    t1_new: usize,
    dirty_end1: usize,
    delta1: isize,
    at2_old: usize,
    at2_new: usize,
    t2_old: usize,
    t2_new: usize,
    dirty_end2: usize,
    delta2: isize,
}

fn map_two_spans(
    prev: &ParagraphLayout,
    old_len: usize,
    content: &str,
    pair: DisjointPair,
) -> Option<TwoSpan> {
    let ps = &prev.paragraphs;
    if ps.is_empty() {
        return None;
    }
    let bytes = content.as_bytes();
    let new_len = bytes.len();
    let delta1 = isize::try_from(pair.i1)
        .ok()?
        .checked_sub(isize::try_from(pair.r1).ok()?)?;
    let delta2 = isize::try_from(pair.i2)
        .ok()?
        .checked_sub(isize::try_from(pair.r2).ok()?)?;
    let total_delta = delta1.checked_add(delta2)?;

    let h1 = prev
        .partition_point_start_byte_le(pair.a1)
        .saturating_sub(1);
    let t1 = prev.partition_point_start_byte_le(pair.a1 + pair.r1);
    let h2 = prev
        .partition_point_start_byte_le(pair.a2)
        .saturating_sub(1);
    let t2 = prev.partition_point_start_byte_le(pair.a2 + pair.r2);
    if !(h1 < t1 && t1 < h2 && h2 < t2 && t2 <= ps.len()) {
        return None;
    }

    let at1 = if h1 == 0 {
        0
    } else {
        let prev_end = prev.paragraph(h1 - 1)?.end_byte();
        let next_start = prev.paragraph_start_byte(h1)?;
        if prev_end >= new_len
            || next_start > new_len
            || !content.is_char_boundary(prev_end)
            || !content.is_char_boundary(next_start)
            || next_line_start(bytes, prev_end) != next_start
        {
            return None;
        }
        next_start
    };
    let t1_old = prev.paragraph_start_byte(t1)?;
    let t1_new = t1_old.checked_add_signed(delta1)?;
    if t1_new < 1
        || t1_new > new_len
        || bytes[t1_new - 1] != b'\n'
        || !content.is_char_boundary(t1_new)
    {
        return None;
    }
    let sep1 = if t1_new >= 2 && bytes.get(t1_new - 2) == Some(&b'\r') {
        2
    } else {
        1
    };
    let dirty_end1 = t1_new.checked_sub(sep1)?;
    if dirty_end1 < at1 || !content.is_char_boundary(dirty_end1) {
        return None;
    }

    let prev_end2_old = prev.paragraph(h2 - 1)?.end_byte();
    let prev_end2_new = prev_end2_old.checked_add_signed(delta1)?;
    let at2_old = prev.paragraph_start_byte(h2)?;
    let at2_new = at2_old.checked_add_signed(delta1)?;
    if t1_old > prev_end2_old
        || prev_end2_new >= new_len
        || at2_new > new_len
        || !content.is_char_boundary(prev_end2_new)
        || !content.is_char_boundary(at2_new)
        || next_line_start(bytes, prev_end2_new) != at2_new
    {
        return None;
    }
    let (t2_old, t2_new, dirty_end2) = if t2 < ps.len() {
        let t2o = prev.paragraph_start_byte(t2)?;
        let t2n = t2o.checked_add_signed(total_delta)?;
        if t2n < 1 || t2n > new_len || bytes[t2n - 1] != b'\n' || !content.is_char_boundary(t2n) {
            return None;
        }
        let sep2 = if t2n >= 2 && bytes.get(t2n - 2) == Some(&b'\r') {
            2
        } else {
            1
        };
        (t2o, t2n, t2n.checked_sub(sep2)?)
    } else {
        (old_len, new_len, new_len)
    };
    if dirty_end2 < at2_new || !content.is_char_boundary(dirty_end2) || at2_old > t2_old {
        return None;
    }
    Some(TwoSpan {
        h1,
        t1,
        h2,
        t2,
        at1,
        t1_old,
        t1_new,
        dirty_end1,
        delta1,
        at2_old,
        at2_new,
        t2_old,
        t2_new,
        dirty_end2,
        delta2,
    })
}

impl TextSystem {
    /// Applies two strictly separated single-range edits (`prev_edit` then `last_edit`) to `prev`
    /// without allocating an intermediate document string or re-keying the untouched middle.
    /// Fails closed to [`SpliceOutcome::Fallback`] on any ambiguity, overlap, direction flip, or
    /// unsupported configuration before mutating `prev`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::paragraphs) fn try_splice_two_paragraphs(
        &mut self,
        spec: &TextInput<'_>,
        input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        (whole, cache_key): (u64, u64),
        prev: &mut Option<Rc<ParagraphLayout>>,
        take_owned_key: Option<u64>,
        valid_hint: Option<(EditHint, bool)>,
        disjoint_spans: bool,
        span_proof: SpanProof,
        style_key: u64,
        forced: Option<Flow>,
        start_flow: Flow,
        can_defer: bool,
    ) -> SpliceOutcome {
        let Some((h, certified)) = valid_hint else {
            return SpliceOutcome::Fallback;
        };
        if matches!(spec.hanging_indent, HangingIndent::Chars(_))
            || spec.is_byte_order()
            || h.preedit.is_some()
        {
            return SpliceOutcome::Fallback;
        }
        let Some(prev_ref) = prev.as_deref() else {
            return SpliceOutcome::Fallback;
        };
        let Some(prev_keyed) = prev_ref.keyed.as_ref() else {
            return SpliceOutcome::Fallback;
        };
        let Some(prev_rev) = prev_keyed.rev.get() else {
            return SpliceOutcome::Fallback;
        };
        if prev_keyed.model_id != Some(h.model_id)
            || prev_keyed.preedit.is_some()
            || prev_keyed.style_key != style_key
            || prev_keyed.start_flow != start_flow
            || prev_keyed.forced != forced
            || prev_keyed.spans.as_deref().is_some_and(|s| !s.is_empty())
        {
            return SpliceOutcome::Fallback;
        }
        let content = spec.content;
        let bytes = content.as_bytes();
        let old_len = prev_keyed.doc_len;
        let Some(pair) =
            resolve_disjoint_two_edits(prev_rev, prev_keyed.text_hash, old_len, h, content)
        else {
            return SpliceOutcome::Fallback;
        };
        let Some(delta1) = isize::try_from(pair.i1)
            .ok()
            .and_then(|i| i.checked_sub(isize::try_from(pair.r1).ok()?))
        else {
            return SpliceOutcome::Fallback;
        };
        let Some(mid_len) = old_len.checked_add_signed(delta1) else {
            return SpliceOutcome::Fallback;
        };
        if old_len > u32::MAX as usize
            || mid_len > u32::MAX as usize
            || content.len() > u32::MAX as usize
        {
            return SpliceOutcome::Fallback;
        }
        let allow_fw = lazy::FixedWrapCfg::input_eligible(input, spec, align, can_defer);
        let can_fw_now = allow_fw
            && max_width.is_some_and(|w| w.is_finite() && w > 0.0)
            && scale.is_finite()
            && scale > 0.0;
        let mut split_prev: Option<Rc<ParagraphLayout>> = None;
        if let Some(pl) = prev_ref.lazy.as_deref() {
            if !can_defer
                || !pl.has_config_parity(spec, scale, style_key, forced, start_flow)
                || (pl.has_fixed_wrap_runs && !can_fw_now)
            {
                return SpliceOutcome::Fallback;
            }
            if input
                && !spec.by_line
                && max_width.is_some_and(|w| w.is_finite() && w > 0.0)
                && pl.waiting_stats.0 == prev_ref.id
            {
                if let Some(s1) = maybe_split_large_waiting_for_edit(
                    prev_ref,
                    pair.a1,
                    pair.a1 + pair.r1,
                    &content[pair.a1..pair.a1 + pair.i1],
                    self.font_state.family_features_hash,
                ) {
                    split_prev = Some(Rc::new(s1));
                }
                if let Some(n2_s) = pair.a2.checked_add_signed(delta1)
                    && let Some(n2_e) = n2_s.checked_add(pair.i2)
                    && let Some(s2) = maybe_split_large_waiting_for_edit(
                        split_prev.as_deref().unwrap_or(prev_ref),
                        pair.a2,
                        pair.a2 + pair.r2,
                        &content[n2_s..n2_e],
                        self.font_state.family_features_hash,
                    )
                {
                    split_prev = Some(Rc::new(s2));
                }
            }
        }
        let use_split = split_prev.is_some();
        let work_ref = split_prev.as_deref().unwrap_or(prev_ref);
        let Some(sp) = map_two_spans(work_ref, old_len, content, pair) else {
            return SpliceOutcome::Fallback;
        };
        let ps = &work_ref.paragraphs;
        let prev_para_len = ps.len();
        let old_mid1 = &ps[sp.h1..sp.t1];
        let old_mid2 = &ps[sp.h2..sp.t2];
        let mid1_waiting = old_mid1.iter().filter(|p| !p.is_shaped()).count();
        let mid2_waiting = old_mid2.iter().filter(|p| !p.is_shaped()).count();
        if let Some(pl) = work_ref.lazy.as_deref() {
            if (mid1_waiting > 0 && !can_splice_waiting_old_mid(spec, input, max_width, old_mid1))
                || (mid2_waiting > 0
                    && !can_splice_waiting_old_mid(spec, input, max_width, old_mid2))
            {
                return SpliceOutcome::Fallback;
            }
            if pl.waiting_stats.0 == work_ref.id {
                if pl.waiting_stats.1 < mid1_waiting.saturating_add(mid2_waiting) {
                    return SpliceOutcome::Fallback;
                }
            } else if mid1_waiting > 0 || mid2_waiting > 0 {
                return SpliceOutcome::Fallback;
            }
        }
        let newline_cap = eager_edit_newline_cap(
            spec,
            input,
            max_width,
            work_ref.lazy.as_deref().map(|l| l.ascii.as_ref()),
        );
        let nl1 = if can_defer && sp.dirty_end1 - sp.at1 >= LAZY_MIN {
            count_newlines(&bytes[sp.at1..sp.dirty_end1])
        } else {
            0
        };
        let nl2 = if can_defer && sp.dirty_end2 - sp.at2_new >= LAZY_MIN {
            count_newlines(&bytes[sp.at2_new..sp.dirty_end2])
        } else {
            0
        };
        let defer1 = can_defer && nl1 >= newline_cap;
        let defer2 = can_defer && nl2 >= newline_cap;
        if (prev_ref.lazy.is_none() && (defer1 || defer2))
            || (defer1 && !can_classify_eager_splice(spec, max_width, nl1, sp.dirty_end1 - sp.at1))
            || (defer2
                && !can_classify_eager_splice(spec, max_width, nl2, sp.dirty_end2 - sp.at2_new))
        {
            return SpliceOutcome::Fallback;
        }
        let head_flow1 = if sp.h1 == 0 {
            start_flow
        } else {
            ps[sp.h1 - 1].flow()
        };
        let entering1 = ps[sp.t1 - 1].flow();
        if dirty_end_flow(&content[sp.at1..sp.dirty_end1], head_flow1, forced) != entering1 {
            return SpliceOutcome::Fallback;
        }
        let head_flow2 = ps[sp.h2 - 1].flow();
        let entering2 = ps[sp.t2 - 1].flow();
        if dirty_end_flow(&content[sp.at2_new..sp.dirty_end2], head_flow2, forced) != entering2 {
            return SpliceOutcome::Fallback;
        }
        let verified_lazy = match work_ref.lazy.as_deref() {
            Some(pl) => match pl.content.splice_checked_two(
                old_len,
                (sp.at1, sp.t1_old, &content[sp.at1..sp.t1_new]),
                (sp.at2_old, sp.t2_old, &content[sp.at2_new..sp.t2_new]),
                content,
                certified,
            ) {
                Some(c) => Some(c),
                None => return SpliceOutcome::RejectBounds,
            },
            None => None,
        };

        let b1 = ReuseBounds {
            head_len: sp.h1,
            tail_start: sp.t1,
            byte_delta: sp.delta1,
            entering: entering1,
            certified,
            edit_old: (pair.a1, pair.a1 + pair.r1),
        };
        let (step1_prev, step1_key) = if use_split {
            (&mut split_prev, Some(cache_key))
        } else {
            (prev, take_owned_key)
        };
        let spliced1 = match self.try_splice_paragraphs(
            spec,
            input,
            scale,
            max_width,
            align,
            (whole, cache_key),
            step1_prev,
            step1_key,
            None,
            b1,
            Some(h),
            &[],
            true,
            disjoint_spans,
            span_proof,
            style_key,
            forced,
            start_flow,
            can_defer,
            SpliceLazyOverride::Intermediate(mid_len),
        ) {
            SpliceOutcome::Spliced(pl) => pl,
            other => return other,
        };
        let p_delta = spliced1.paragraphs.len() as isize - prev_para_len as isize;
        let (Some(h2_mid), Some(t2_mid), Some(e2_s), Some(e2_e)) = (
            sp.h2.checked_add_signed(p_delta),
            sp.t2.checked_add_signed(p_delta),
            pair.a2.checked_add_signed(sp.delta1),
            (pair.a2 + pair.r2).checked_add_signed(sp.delta1),
        ) else {
            return SpliceOutcome::RejectBounds;
        };
        let b2 = ReuseBounds {
            head_len: h2_mid,
            tail_start: t2_mid,
            byte_delta: sp.delta2,
            entering: entering2,
            certified,
            edit_old: (e2_s, e2_e),
        };
        let mut mid_rc = Some(Rc::new(spliced1));
        match self.try_splice_paragraphs(
            spec,
            input,
            scale,
            max_width,
            align,
            (whole, cache_key),
            &mut mid_rc,
            Some(cache_key),
            None,
            b2,
            Some(h),
            &[],
            true,
            disjoint_spans,
            span_proof,
            style_key,
            forced,
            start_flow,
            can_defer,
            SpliceLazyOverride::Preverified(verified_lazy),
        ) {
            SpliceOutcome::Spliced(pl) => {
                note_two_splice_hit();
                SpliceOutcome::Spliced(pl)
            }
            _ => SpliceOutcome::RejectBounds,
        }
    }
}
