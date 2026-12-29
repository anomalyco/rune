//! Run-boundary seam selection, 0-ULP overlap verification, and Stage-1 [`ShapedParagraph`] tail
//! splicing for [`super::StreamAppendCache`].

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::engine::FontMetrics;
use crate::engine::shaped::{L1_ENTRY_INDEX_MASK, L1_ENTRY_X9_BIT, ShapedParagraph, ShapedRare};
use crate::engine::spans::SpanStyleMetrics;

/// Minimum kept prefix bytes before `seam_byte` so splicing beats full shaping.
const MIN_KEEP_BYTES: usize = 256;
/// Minimum guard bytes in `cut_byte..seam_byte` (every `PUNCT_CHARS` scalar is `<= 3` bytes, so
/// `48` bytes is at least `16` scalars, covering `MAX_CONTEXT_CODEPOINTS` and UAX #14/#29 state).
const MIN_PRE_GUARD_BYTES: usize = 48;
/// Preferred maximum guard bytes in `cut_byte..seam_byte`.
const MAX_PRE_GUARD_BYTES: usize = 256;
/// Minimum unchanged bytes in `seam_byte..old_len` so `old.runs[seam_ri - 1]` keeps an identical
/// `MAX_CONTEXT_CODEPOINTS` post-context after appending at `old_len`.
const MIN_POST_GUARD_BYTES: usize = 24;
/// Minimum verified overlap clusters strictly after `tail`'s first cluster ending at `seam_byte`.
const MIN_OVERLAP_CLUSTERS: usize = 8;
/// Maximum overlap clusters checked immediately before `seam_byte`.
const MAX_OVERLAP_CLUSTERS: usize = 16;
/// Matches `VisualItem`'s 24-bit `style_index` field (`VI_META_MASK`).
const MAX_STYLE_INDEX: u32 = 0x00FF_FFFF;
/// Trailing window of existing `span_metrics` scanned to deduplicate overlap styles.
const STYLE_DEDUP_WINDOW: usize = 128;

const _: () = {
    assert!(MIN_PRE_GUARD_BYTES >= rune_font::MAX_CONTEXT_CODEPOINTS * 3);
    assert!(MIN_POST_GUARD_BYTES >= rune_font::MAX_CONTEXT_CODEPOINTS * 3);
    assert!(MIN_KEEP_BYTES > MIN_PRE_GUARD_BYTES);
};

#[inline]
pub(super) fn shaped_is_eligible(s: &ShapedParagraph) -> bool {
    s.base_level.to_u8() == 0
        && s.para_base_levels.is_empty()
        && s.inline_boxes.is_empty()
        && s.logical_items().is_empty()
        && s.large_cluster_byte_lens().is_empty()
        && s.large_cluster_glyph_lens().is_empty()
        && s.large_run_coords().is_empty()
        && !s.span_metrics.is_empty()
        && s.span_metrics.len() == s.span_flags.len()
        && s.run_style_indices.len() == s.runs.len()
        && (s.style_span_ids.is_empty() || s.style_span_ids.len() == s.span_metrics.len())
        && s.caller_span_id(0) == 0
        && s.runs.iter().all(|r| !r.is_rtl())
}

#[inline]
fn isolate_depth_before(events: &[(u32, i8)], cluster_idx: u32) -> usize {
    let mut depth = 0usize;
    for &(ci, delta) in events {
        if ci >= cluster_idx {
            break;
        }
        if delta > 0 {
            depth += 1;
        } else {
            depth = depth.saturating_sub(1);
        }
    }
    depth
}

/// Picks `(cut_byte, seam_ri, seam_byte)` on `old` such that `seam_byte` is a `ShapedRun`
/// boundary and `cut_byte` sits at isolate depth `0` with enough guard context on both sides.
pub(super) fn choose_cut_and_seam(
    old: &ShapedParagraph,
    old_text: &str,
    new_len: usize,
) -> Option<(usize, usize, usize)> {
    let old_len = old_text.len();
    let bytes = old_text.as_bytes();
    if old.runs.len() < 2 || old_len < MIN_KEEP_BYTES + MIN_POST_GUARD_BYTES {
        return None;
    }
    let mut chosen_seam = None;
    for ri in (1..old.runs.len()).rev() {
        let r = &old.runs[ri];
        let prev = &old.runs[ri - 1];
        let sb = r.byte_start as usize;
        if sb < MIN_KEEP_BYTES {
            break;
        }
        if old_len - sb < MIN_POST_GUARD_BYTES {
            continue;
        }
        if r.byte_start != prev.byte_end
            || r.cluster_start != prev.cluster_end
            || r.glyph_start != prev.glyph_end
            || r.cluster_start >= r.cluster_end
            || !old_text.is_char_boundary(sb)
            || old.clusters[r.cluster_start as usize].is_ligature_cont()
        {
            continue;
        }
        // Require at least one printable non-space ASCII byte after the seam so UAX #9 trailing
        // L1 reset at `old_len` cannot reach back across `seam_byte`.
        if !bytes[sb..old_len].iter().any(|&b| (0x21..=0x7E).contains(&b)) {
            continue;
        }
        chosen_seam = Some((ri, sb));
        break;
    }
    let (seam_ri, seam_byte) = chosen_seam?;
    // Require keeping at least a quarter of the new paragraph to avoid splice-only overhead.
    if seam_byte.saturating_mul(4) < new_len {
        return None;
    }

    // Prefer an earlier `ShapedRun` boundary within `[MIN_PRE_GUARD_BYTES, MAX_PRE_GUARD_BYTES]`.
    for ri in (1..seam_ri).rev() {
        let r = &old.runs[ri];
        let b = r.byte_start as usize;
        let gap = seam_byte - b;
        if gap < MIN_PRE_GUARD_BYTES {
            continue;
        }
        if gap > MAX_PRE_GUARD_BYTES {
            break;
        }
        if old_text.is_char_boundary(b)
            && bytes[b..seam_byte].contains(&b' ')
            && isolate_depth_before(&old.isolate_events, r.cluster_start) == 0
        {
            return Some((b, seam_ri, seam_byte));
        }
    }

    // Otherwise fall back to an ASCII space inside the preceding guard window (the guard prefix is
    // discarded after shaping, so `seam_ri` itself is still shaped from its exact run boundary).
    let lo = seam_byte.saturating_sub(MAX_PRE_GUARD_BYTES).max(1);
    let hi = seam_byte - MIN_PRE_GUARD_BYTES;
    for b in (lo..=hi).rev() {
        if bytes[b] != b' ' {
            continue;
        }
        let b32 = b as u32;
        let ci = old.clusters.partition_point(|c| c.byte_start < b32);
        if let Some(c) = old.clusters.get(ci)
            && c.byte_start == b32
            && !c.is_ligature_cont()
            && isolate_depth_before(&old.isolate_events, ci as u32) == 0
        {
            return Some((b, seam_ri, seam_byte));
        }
    }
    None
}

#[inline]
fn font_metrics_eq(a: FontMetrics, b: FontMetrics) -> bool {
    a.ascent.to_bits() == b.ascent.to_bits()
        && a.descent.to_bits() == b.descent.to_bits()
        && a.leading.to_bits() == b.leading.to_bits()
        && a.underline_offset.to_bits() == b.underline_offset.to_bits()
        && a.underline_size.to_bits() == b.underline_size.to_bits()
        && a.strikethrough_offset.to_bits() == b.strikethrough_offset.to_bits()
        && a.strikethrough_size.to_bits() == b.strikethrough_size.to_bits()
        && a.cap_height.map(f32::to_bits) == b.cap_height.map(f32::to_bits)
        && a.x_height.map(f32::to_bits) == b.x_height.map(f32::to_bits)
}

#[inline]
fn span_metrics_eq(a: SpanStyleMetrics, b: SpanStyleMetrics) -> bool {
    a.ascent.to_bits() == b.ascent.to_bits()
        && a.descent.to_bits() == b.descent.to_bits()
        && a.over.to_bits() == b.over.to_bits()
        && a.under.to_bits() == b.under.to_bits()
        && a.baseline_offset.to_bits() == b.baseline_offset.to_bits()
        && a.letter_spacing.to_bits() == b.letter_spacing.to_bits()
        && a.word_spacing.to_bits() == b.word_spacing.to_bits()
}

fn clusters_match(
    old: &ShapedParagraph,
    oci: usize,
    tail: &ShapedParagraph,
    tci: usize,
    cut_u32: u32,
) -> bool {
    let (oc, tc) = (old.clusters[oci], tail.clusters[tci]);
    if tc.byte_start.checked_add(cut_u32) != Some(oc.byte_start)
        || oc.byte_len != tc.byte_len
        || oc.flags != tc.flags
        || oc.advance.to_bits() != tc.advance.to_bits()
        || old.l1_class(oci) != tail.l1_class(tci)
    {
        return false;
    }
    if oc.is_inline_glyph() {
        return oc.glyph_data == tc.glyph_data;
    }
    let gl = oc.glyph_len();
    let (os, ts) = (oc.glyph_data as usize, tc.glyph_data as usize);
    if gl == 0 {
        return true;
    }
    let (Some(og), Some(tg)) = (old.glyphs.get(os..os + gl), tail.glyphs.get(ts..ts + gl)) else {
        return false;
    };
    og.iter().zip(tg.iter()).all(|(a, b)| {
        a.id == b.id
            && a.x.to_bits() == b.x.to_bits()
            && a.y.to_bits() == b.y.to_bits()
            && a.advance.to_bits() == b.advance.to_bits()
    })
}

fn intern_coords(pool: &mut Vec<i16>, coords: &[i16]) -> Option<(u16, u16)> {
    if coords.is_empty() {
        return Some((0, 0));
    }
    let len = u16::try_from(coords.len()).ok()?;
    if len == u16::MAX {
        return None;
    }
    if let Some(pos) = pool.windows(coords.len()).position(|w| w == coords)
        && pos < usize::from(u16::MAX)
    {
        return Some((pos as u16, len));
    }
    let start = pool.len();
    if start >= usize::from(u16::MAX) {
        return None;
    }
    pool.extend_from_slice(coords);
    Some((start as u16, len))
}

pub(super) fn splice_shaped_tail(
    old: &ShapedParagraph,
    tail: &ShapedParagraph,
    cut_byte: usize,
    seam_ri: usize,
    seam_byte: usize,
    new_len: usize,
    span_id_map: &[u32],
) -> Option<Arc<ShapedParagraph>> {
    if !shaped_is_eligible(tail)
        || tail.base_level != old.base_level
        || tail.quantize != old.quantize
        || !span_metrics_eq(tail.span_metrics[0], old.span_metrics[0])
        || tail.span_flags[0] != old.span_flags[0]
    {
        return None;
    }
    let cut_u32 = u32::try_from(cut_byte).ok()?;
    let rel_seam = u32::try_from(seam_byte.checked_sub(cut_byte)?).ok()?;
    let new_text_len = u32::try_from(new_len).ok()?;

    let tail_seam_ri = tail.runs.partition_point(|r| r.byte_start < rel_seam);
    if tail_seam_ri == 0 || tail_seam_ri >= tail.runs.len() {
        return None;
    }
    let (tr_prev, tr_seam) = (&tail.runs[tail_seam_ri - 1], &tail.runs[tail_seam_ri]);
    if tr_seam.byte_start != rel_seam
        || tr_prev.byte_end != rel_seam
        || tr_seam.cluster_start != tr_prev.cluster_end
        || tr_seam.glyph_start != tr_prev.glyph_end
        || tr_seam.cluster_start >= tr_seam.cluster_end
    {
        return None;
    }
    let or_prev = &old.runs[seam_ri - 1];
    if old.faces[or_prev.face_id as usize] != tail.faces[tr_prev.face_id as usize]
        || or_prev.font_size.to_bits() != tr_prev.font_size.to_bits()
        || or_prev.mono_shift_px.to_bits() != tr_prev.mono_shift_px.to_bits()
        || or_prev.synth_bold != tr_prev.synth_bold
        || or_prev.bidi_level != tr_prev.bidi_level
        || or_prev.flags != tr_prev.flags
        || !font_metrics_eq(
            old.font_metrics[or_prev.metrics_index as usize],
            tail.font_metrics[tr_prev.metrics_index as usize],
        )
        || old.run_coords(seam_ri - 1) != tail.run_coords(tail_seam_ri - 1)
    {
        return None;
    }

    let old_seam_ci = old.runs[seam_ri].cluster_start as usize;
    let old_seam_gi = old.runs[seam_ri].glyph_start as usize;
    let tail_seam_ci = tr_seam.cluster_start as usize;
    let tail_seam_gi = tr_seam.glyph_start as usize;
    if old_seam_gi > old.glyphs.len()
        || tail_seam_gi > tail.glyphs.len()
        || tail_seam_ci <= MIN_OVERLAP_CLUSTERS
        || old_seam_ci < MIN_OVERLAP_CLUSTERS
        || tail.clusters[tail_seam_ci].is_ligature_cont()
    {
        return None;
    }
    // Verify overlap clusters strictly after `tail`'s start-of-string cluster 0, plus the seam
    // cluster itself, at 0-ULP fidelity.
    let check_n = (tail_seam_ci - 1).min(MAX_OVERLAP_CLUSTERS).min(old_seam_ci);
    if check_n < MIN_OVERLAP_CLUSTERS {
        return None;
    }
    for k in 1..=check_n {
        if !clusters_match(old, old_seam_ci - k, tail, tail_seam_ci - k, cut_u32) {
            return None;
        }
    }
    if !clusters_match(old, old_seam_ci, tail, tail_seam_ci, cut_u32) {
        return None;
    }
    if isolate_depth_before(&old.isolate_events, old_seam_ci as u32)
        != isolate_depth_before(&tail.isolate_events, tail_seam_ci as u32)
    {
        return None;
    }

    let mut faces = old.faces.clone();
    let mut face_map = Vec::with_capacity(tail.faces.len());
    for tf in &tail.faces {
        let idx = match faces.iter().position(|f| f == tf) {
            Some(i) => i,
            None => {
                let i = faces.len();
                faces.push(tf.clone());
                i
            }
        };
        face_map.push(u32::try_from(idx).ok()?);
    }

    let mut font_metrics = old.font_metrics.clone();
    let mut metrics_map = Vec::with_capacity(tail.font_metrics.len());
    for &tm in &tail.font_metrics {
        let idx = match font_metrics.iter().position(|&m| font_metrics_eq(m, tm)) {
            Some(i) => i,
            None => {
                let i = font_metrics.len();
                font_metrics.push(tm);
                i
            }
        };
        metrics_map.push(u32::try_from(idx).ok()?);
    }

    let mut normalized_coords = old.normalized_coords.clone();
    let mut span_metrics = old.span_metrics.clone();
    let mut span_flags = old.span_flags.clone();
    let mut style_span_ids = old.style_span_ids.clone();
    let old_style_len = old.span_metrics.len();
    let mut style_map = vec![u32::MAX; tail.span_metrics.len()];
    style_map[0] = 0;

    let mut intern_style = |tsi: u32| -> Option<u32> {
        let slot = *style_map.get(tsi as usize)?;
        if slot != u32::MAX {
            return Some(slot);
        }
        let tm = tail.span_metrics[tsi as usize];
        let tf = tail.span_flags[tsi as usize];
        let mapped_id = *span_id_map.get(tail.caller_span_id(tsi) as usize)?;
        // Keep `style_map` injective and never collapse a non-default tail style onto slot 0,
        // so multi-span runs (e.g. an unclosed LRI override sharing default metrics) split into
        // the exact same `GlyphSliceRecord` boundaries as cold shaping.
        let scan_lo = old_style_len.saturating_sub(STYLE_DEDUP_WINDOW).max(1);
        for i in (scan_lo..old_style_len).rev() {
            let idx = i as u32;
            let cid = style_span_ids.get(i).copied().unwrap_or(idx);
            if cid == mapped_id
                && span_flags[i] == tf
                && span_metrics_eq(span_metrics[i], tm)
                && !style_map.contains(&idx)
            {
                style_map[tsi as usize] = idx;
                return Some(idx);
            }
        }
        let new_si = u32::try_from(span_metrics.len()).ok()?;
        if new_si > MAX_STYLE_INDEX {
            return None;
        }
        if !style_span_ids.is_empty() {
            style_span_ids.push(mapped_id);
        } else if mapped_id != new_si {
            style_span_ids.reserve(new_si as usize + 1);
            style_span_ids.extend(0..new_si);
            style_span_ids.push(mapped_id);
        }
        span_metrics.push(tm);
        span_flags.push(tf);
        style_map[tsi as usize] = new_si;
        Some(new_si)
    };

    let (old_ci32, tail_ci32) = (old_seam_ci as u32, tail_seam_ci as u32);
    let (old_gi32, tail_gi32) = (old_seam_gi as u32, tail_seam_gi as u32);
    let tail_run_count = tail.runs.len() - tail_seam_ri;
    let mut runs = Vec::with_capacity(seam_ri + tail_run_count);
    let mut run_style_indices = Vec::with_capacity(seam_ri + tail_run_count);
    runs.extend_from_slice(&old.runs[..seam_ri]);
    run_style_indices.extend_from_slice(&old.run_style_indices[..seam_ri]);
    for tri in tail_seam_ri..tail.runs.len() {
        let mut r = tail.runs[tri];
        r.byte_start = r.byte_start.checked_add(cut_u32)?;
        r.byte_end = r.byte_end.checked_add(cut_u32)?;
        r.cluster_start = old_ci32.checked_add(r.cluster_start.checked_sub(tail_ci32)?)?;
        r.cluster_end = old_ci32.checked_add(r.cluster_end.checked_sub(tail_ci32)?)?;
        r.glyph_start = old_gi32.checked_add(r.glyph_start.checked_sub(tail_gi32)?)?;
        r.glyph_end = old_gi32.checked_add(r.glyph_end.checked_sub(tail_gi32)?)?;
        r.face_id = *face_map.get(r.face_id as usize)?;
        r.metrics_index = *metrics_map.get(r.metrics_index as usize)?;
        r.span_id = *span_id_map.get(r.span_id as usize)?;
        let (cs, cl) = intern_coords(&mut normalized_coords, tail.run_coords(tri))?;
        r.coords_start = cs;
        r.coords_len = cl;
        let new_si = intern_style(tail.run_style_indices[tri])?;
        runs.push(r);
        run_style_indices.push(new_si);
    }

    let total_clusters = old_seam_ci + (tail.clusters.len() - tail_seam_ci);
    let mut clusters = Vec::with_capacity(total_clusters);
    clusters.extend_from_slice(&old.clusters[..old_seam_ci]);
    for &tc in &tail.clusters[tail_seam_ci..] {
        let mut c = tc;
        c.byte_start = c.byte_start.checked_add(cut_u32)?;
        if !c.is_inline_glyph() {
            c.glyph_data = if c.glyph_len() > 0 {
                old_gi32.checked_add(c.glyph_data.checked_sub(tail_gi32)?)?
            } else {
                0
            };
        }
        clusters.push(c);
    }

    let mut glyphs = Vec::with_capacity(old_seam_gi + (tail.glyphs.len() - tail_seam_gi));
    glyphs.extend_from_slice(&old.glyphs[..old_seam_gi]);
    glyphs.extend_from_slice(&tail.glyphs[tail_seam_gi..]);

    let old_iso_end = old.isolate_events.partition_point(|&(ci, _)| ci < old_ci32);
    let tail_iso_start = tail.isolate_events.partition_point(|&(ci, _)| ci < tail_ci32);
    let mut isolate_events =
        Vec::with_capacity(old_iso_end + (tail.isolate_events.len() - tail_iso_start));
    isolate_events.extend_from_slice(&old.isolate_events[..old_iso_end]);
    for &(ci, d) in &tail.isolate_events[tail_iso_start..] {
        isolate_events.push((old_ci32.checked_add(ci - tail_ci32)?, d));
    }

    let old_l1_end = old
        .l1_resettable_clusters
        .partition_point(|&e| (e & L1_ENTRY_INDEX_MASK) < old_ci32);
    let tail_l1_start = tail
        .l1_resettable_clusters
        .partition_point(|&e| (e & L1_ENTRY_INDEX_MASK) < tail_ci32);
    let mut l1_resettable_clusters =
        Vec::with_capacity(old_l1_end + (tail.l1_resettable_clusters.len() - tail_l1_start));
    l1_resettable_clusters.extend_from_slice(&old.l1_resettable_clusters[..old_l1_end]);
    for &e in &tail.l1_resettable_clusters[tail_l1_start..] {
        let new_ci = old_ci32.checked_add((e & L1_ENTRY_INDEX_MASK) - tail_ci32)?;
        if new_ci > L1_ENTRY_INDEX_MASK {
            return None;
        }
        l1_resettable_clusters.push((e & L1_ENTRY_X9_BIT) | new_ci);
    }

    let (old_csi, tail_csi) = (old.cluster_style_indices(), tail.cluster_style_indices());
    let cluster_style_indices = if old_csi.is_empty() && tail_csi.is_empty() {
        Vec::new()
    } else {
        let mut csi = Vec::with_capacity(total_clusters);
        if !old_csi.is_empty() {
            csi.extend_from_slice(&old_csi[..old_seam_ci]);
        } else {
            for (ri, r) in old.runs[..seam_ri].iter().enumerate() {
                let si = old.run_style_indices[ri];
                csi.resize(csi.len() + (r.cluster_end - r.cluster_start) as usize, si);
            }
        }
        if !tail_csi.is_empty() {
            for &tsi in &tail_csi[tail_seam_ci..] {
                csi.push(intern_style(tsi)?);
            }
        } else {
            for (rel, r) in tail.runs[tail_seam_ri..].iter().enumerate() {
                let si = run_style_indices[seam_ri + rel];
                csi.resize(csi.len() + (r.cluster_end - r.cluster_start) as usize, si);
            }
        }
        csi
    };

    let (old_la, tail_la) = (old.ligature_advances(), tail.ligature_advances());
    let old_la_end = old_la.partition_point(|&(ci, _)| ci < old_ci32);
    let tail_la_start = tail_la.partition_point(|&(ci, _)| ci < tail_ci32);
    let mut ligature_advances = Vec::with_capacity(old_la_end + (tail_la.len() - tail_la_start));
    ligature_advances.extend_from_slice(&old_la[..old_la_end]);
    for &(ci, adv) in &tail_la[tail_la_start..] {
        ligature_advances.push((old_ci32.checked_add(ci - tail_ci32)?, adv));
    }

    Some(Arc::new(ShapedParagraph {
        text_len: new_text_len,
        base_level: old.base_level,
        quantize: old.quantize,
        has_notdef: old.has_notdef || tail.has_notdef,
        runs,
        clusters,
        glyphs,
        faces,
        font_metrics,
        normalized_coords,
        span_metrics,
        span_flags,
        style_span_ids,
        run_style_indices,
        para_base_levels: Vec::new(),
        isolate_events,
        inline_boxes: Vec::new(),
        l1_resettable_clusters,
        rare: ShapedRare {
            cluster_style_indices,
            ligature_advances,
            ..ShapedRare::default()
        }
        .into_non_empty_box(),
    }))
}
