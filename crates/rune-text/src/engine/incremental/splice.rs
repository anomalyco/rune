//! Lossless 21-field [`ShapedParagraph`] splice combining an untouched prefix and suffix from
//! `old` with a newly shaped window from `win` in `O(window + runs)` time.

#![forbid(unsafe_code)]

use std::sync::Arc;

use super::super::shaped::{
    L1Class, L1_ENTRY_INDEX_MASK, L1_ENTRY_X9_BIT, LogicalItem, ShapedCluster, ShapedFace,
    ShapedParagraph, ShapedParagraphBuilder, ShapedRare, ShapedRun,
};
use super::super::unicode::Whitespace;
use super::super::FontMetrics;

/// Stack-backed deduplicated list of run indices whose `advance` must be recomputed after splicing.
/// Most splices dirty at most 4 seam runs (avoiding a heap allocation); larger bursts spill to a
/// `Vec` while preserving insertion order and deduplication.
pub(super) enum DirtyAdvances {
    Inline { buf: [usize; 4], len: u8 },
    Heap(Vec<usize>),
}

impl DirtyAdvances {
    #[inline]
    pub(super) const fn new() -> Self {
        Self::Inline {
            buf: [0; 4],
            len: 0,
        }
    }

    /// Appends `idx` if not already present, preserving insertion order.
    #[inline]
    pub(super) fn push(&mut self, idx: usize) {
        if self.as_slice().contains(&idx) {
            return;
        }
        match self {
            Self::Inline { buf, len } if (*len as usize) < buf.len() => {
                buf[*len as usize] = idx;
                *len += 1;
            }
            Self::Inline { buf, len } => {
                let mut heap = Vec::with_capacity((*len as usize) + 4);
                heap.extend_from_slice(&buf[..*len as usize]);
                heap.push(idx);
                *self = Self::Heap(heap);
            }
            Self::Heap(heap) => heap.push(idx),
        }
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[usize] {
        match self {
            Self::Inline { buf, len } => &buf[..*len as usize],
            Self::Heap(heap) => heap.as_slice(),
        }
    }
}

/// Lossless byte length of cluster `ci` inside a [`ShapedParagraphBuilder`].
#[inline]
pub(super) fn win_cluster_byte_len(win: &ShapedParagraphBuilder, ci: usize) -> usize {
    let raw = win.clusters[ci].byte_len;
    if raw < u16::MAX {
        usize::from(raw)
    } else {
        win.large_cluster_byte_lens
            .binary_search_by_key(&(ci as u32), |&(c, _)| c)
            .map_or(usize::from(raw), |p| win.large_cluster_byte_lens[p].1 as usize)
    }
}

/// Lossless glyph count of cluster `ci` inside a [`ShapedParagraphBuilder`].
#[inline]
pub(super) fn win_cluster_glyph_len(win: &ShapedParagraphBuilder, ci: usize) -> usize {
    let c = win.clusters[ci];
    if c.is_inline_glyph() {
        return 1;
    }
    let raw = c.glyph_len();
    if raw < u8::MAX as usize {
        raw
    } else {
        win.large_cluster_glyph_lens
            .binary_search_by_key(&(ci as u32), |&(c_idx, _)| c_idx)
            .map_or(raw, |p| win.large_cluster_glyph_lens[p].1 as usize)
    }
}

/// Lossless normalized variation coordinates slice for run `ri` inside a [`ShapedParagraphBuilder`].
#[inline]
pub(super) fn win_run_coords(win: &ShapedParagraphBuilder, ri: usize) -> &[i16] {
    let r = &win.runs[ri];
    if r.coords_start < u16::MAX {
        let s = usize::from(r.coords_start);
        &win.normalized_coords[s..s + usize::from(r.coords_len)]
    } else if let Ok(p) =
        win.large_run_coords.binary_search_by_key(&(ri as u32), |&(idx, _, _)| idx)
    {
        let (_, s, l) = win.large_run_coords[p];
        &win.normalized_coords[s as usize..(s + l) as usize]
    } else {
        &[]
    }
}

/// UAX #9 Rule L1 classification of cluster `ci` inside a [`ShapedParagraphBuilder`].
#[inline]
pub(super) fn win_l1_class(win: &ShapedParagraphBuilder, ci: usize) -> L1Class {
    match win.clusters[ci].whitespace() {
        Whitespace::Space
        | Whitespace::IdeographicSpace
        | Whitespace::Tab
        | Whitespace::Newline
        | Whitespace::ControlWhitespace => L1Class::Resettable,
        Whitespace::NoBreakSpace => L1Class::Other,
        Whitespace::OtherSpaceSeparator | Whitespace::None => {
            if win.l1_resettable_clusters.is_empty() {
                return L1Class::Other;
            }
            let target = (ci as u32) & L1_ENTRY_INDEX_MASK;
            match win
                .l1_resettable_clusters
                .binary_search_by_key(&target, |&entry| entry & L1_ENTRY_INDEX_MASK)
            {
                Ok(pos) => {
                    if (win.l1_resettable_clusters[pos] & L1_ENTRY_X9_BIT) != 0 {
                        L1Class::X9Transparent
                    } else {
                        L1Class::Resettable
                    }
                }
                Err(_) => L1Class::Other,
            }
        }
    }
}

/// Exact ligature atom advance entry (if any) for cluster `ci` in `table`.
#[inline]
pub(super) fn lookup_ligature_advance(table: &[(u32, f32)], ci: usize) -> Option<f32> {
    table
        .binary_search_by_key(&(ci as u32), |&(c, _)| c)
        .ok()
        .map(|p| table[p].1)
}

#[inline]
fn shift_u32(v: u32, delta: isize) -> Option<u32> {
    let shifted = (v as isize).checked_add(delta)?;
    u32::try_from(shifted).ok()
}

/// Exact glyph boundary immediately after prefix `0..cluster_end` in `runs`/`clusters`.
fn prefix_glyph_end(
    runs: &[ShapedRun],
    clusters: &[ShapedCluster],
    large_glyph_lens: &[(u32, u32)],
    total_glyphs: usize,
    cluster_end: usize,
) -> usize {
    if cluster_end == 0 {
        return 0;
    }
    if cluster_end >= clusters.len() {
        return total_glyphs;
    }
    let ri = runs.partition_point(|r| (r.cluster_end as usize) < cluster_end);
    let run = &runs[ri];
    if cluster_end == run.cluster_end as usize {
        return run.glyph_end as usize;
    }
    let mut ci = cluster_end;
    while ci > run.cluster_start as usize {
        ci -= 1;
        let c = clusters[ci];
        if !c.is_inline_glyph() {
            let gl = cluster_glyph_len_raw(c, ci, large_glyph_lens);
            if gl > 0 {
                return c.glyph_data as usize + gl;
            }
        }
    }
    run.glyph_start as usize
}

/// Exact glyph start for suffix `cluster_start..clusters.len()` in `runs`/`clusters`.
fn suffix_glyph_start(
    runs: &[ShapedRun],
    clusters: &[ShapedCluster],
    large_glyph_lens: &[(u32, u32)],
    total_glyphs: usize,
    cluster_start: usize,
) -> usize {
    if cluster_start == 0 {
        return 0;
    }
    if cluster_start >= clusters.len() {
        return total_glyphs;
    }
    let ri = runs.partition_point(|r| (r.cluster_end as usize) <= cluster_start);
    let run = &runs[ri];
    if cluster_start == run.cluster_start as usize {
        return run.glyph_start as usize;
    }
    for (ci, &c) in clusters
        .iter()
        .enumerate()
        .take(run.cluster_end as usize)
        .skip(cluster_start)
    {
        if !c.is_inline_glyph() {
            let gl = cluster_glyph_len_raw(c, ci, large_glyph_lens);
            if gl > 0 {
                return c.glyph_data as usize;
            }
        }
    }
    run.glyph_end as usize
}

#[inline]
fn cluster_glyph_len_raw(
    c: ShapedCluster,
    ci: usize,
    large_glyph_lens: &[(u32, u32)],
) -> usize {
    if c.is_inline_glyph() {
        return 1;
    }
    let raw = c.glyph_len();
    if raw < u8::MAX as usize {
        raw
    } else {
        large_glyph_lens
            .binary_search_by_key(&(ci as u32), |&(idx, _)| idx)
            .map_or(raw, |p| large_glyph_lens[p].1 as usize)
    }
}

fn sum_cluster_advances(clusters: &[ShapedCluster], ligs: &[(u32, f32)], start: usize, end: usize) -> f32 {
    let mut sum = 0.0_f32;
    let mut ci = start;
    while ci < end {
        let mut atom_end = ci + 1;
        while atom_end < end && clusters[atom_end].is_ligature_cont() {
            atom_end += 1;
        }
        if atom_end - ci == 1 {
            sum += clusters[ci].advance;
        } else if let Some(adv) = lookup_ligature_advance(ligs, ci) {
            sum += adv;
        } else {
            for c in &clusters[ci..atom_end] {
                sum += c.advance;
            }
        }
        ci = atom_end;
    }
    sum
}

struct RunEmitter {
    runs: Vec<ShapedRun>,
    run_style_indices: Vec<u32>,
    faces: Vec<ShapedFace>,
    font_metrics: Vec<FontMetrics>,
    normalized_coords: Vec<i16>,
    large_run_coords: Vec<(u32, u32, u32)>,
}

impl RunEmitter {
    fn from_old(old: &ShapedParagraph, cap_runs: usize) -> Self {
        Self {
            runs: Vec::with_capacity(cap_runs),
            run_style_indices: Vec::with_capacity(cap_runs),
            faces: old.faces.to_vec(),
            font_metrics: old.font_metrics.to_vec(),
            normalized_coords: Vec::with_capacity(old.normalized_coords.len()),
            large_run_coords: Vec::new(),
        }
    }

    fn intern_face(&mut self, face: &ShapedFace) -> u32 {
        if let Some(pos) = self.faces.iter().position(|f| {
            f.blob.id() == face.blob.id()
                && f.index == face.index
                && f.synthesis == face.synthesis
        }) {
            return pos as u32;
        }
        let id = self.faces.len() as u32;
        self.faces.push(face.clone());
        id
    }

    fn intern_metrics(&mut self, metrics: FontMetrics) -> u32 {
        if let Some(pos) = self.font_metrics.iter().position(|m| m == &metrics) {
            return pos as u32;
        }
        let id = self.font_metrics.len() as u32;
        self.font_metrics.push(metrics);
        id
    }

    fn last_coords(&self) -> &[i16] {
        let Some(last) = self.runs.last() else { return &[] };
        let last_idx = self.runs.len() - 1;
        if last.coords_start < u16::MAX {
            let s = usize::from(last.coords_start);
            &self.normalized_coords[s..s + usize::from(last.coords_len)]
        } else if let Ok(p) = self
            .large_run_coords
            .binary_search_by_key(&(last_idx as u32), |&(ri, _, _)| ri)
        {
            let (_, s, l) = self.large_run_coords[p];
            &self.normalized_coords[s as usize..(s + l) as usize]
        } else {
            &[]
        }
    }

    fn push_verbatim(&mut self, mut run: ShapedRun, style_idx: u32, coords: &[i16]) {
        if run.cluster_start >= run.cluster_end {
            return;
        }
        let run_idx = self.runs.len() as u32;
        let start = self.normalized_coords.len();
        let len = coords.len();
        self.normalized_coords.extend_from_slice(coords);
        if start < u16::MAX as usize && len <= u16::MAX as usize {
            run.coords_start = start as u16;
            run.coords_len = len as u16;
        } else {
            self.large_run_coords.push((run_idx, start as u32, len as u32));
            run.coords_start = u16::MAX;
            run.coords_len = 0;
        }
        self.run_style_indices.push(style_idx);
        self.runs.push(run);
    }

    /// Appends `run`, coalescing with the immediately preceding run when all attributes match.
    /// Returns `(run_index, coalesced)` when a non-empty run was emitted; caller recomputes
    /// `advance` in exact left-to-right `Shaper` order whenever `coalesced` or the run was split.
    fn push_or_coalesce(&mut self, run: ShapedRun, style_idx: u32, coords: &[i16]) -> Option<(usize, bool)> {
        if run.cluster_start >= run.cluster_end {
            return None;
        }
        let can_coalesce = self.runs.last().is_some_and(|prev| {
            let prev_style = *self.run_style_indices.last().unwrap_or(&0);
            prev_style == style_idx
                && prev.face_id == run.face_id
                && prev.span_id == run.span_id
                && prev.font_size.to_bits() == run.font_size.to_bits()
                && prev.mono_shift_px.to_bits() == run.mono_shift_px.to_bits()
                && prev.metrics_index == run.metrics_index
                && prev.bidi_level == run.bidi_level
                && prev.synth_bold == run.synth_bold
                && prev.flags == run.flags
                && prev.byte_end == run.byte_start
                && prev.cluster_end == run.cluster_start
                && prev.glyph_end == run.glyph_start
                && self.last_coords() == coords
        });
        if can_coalesce {
            let idx = self.runs.len() - 1;
            let prev = &mut self.runs[idx];
            prev.byte_end = run.byte_end;
            prev.cluster_end = run.cluster_end;
            prev.glyph_end = run.glyph_end;
            return Some((idx, true));
        }
        self.push_verbatim(run, style_idx, coords);
        Some((self.runs.len() - 1, false))
    }
}

/// Splices `old[..left_seam]`, `win[win_left_seam..win_right_seam]`, and `old[old_right_seam..]`
/// into a fresh immutable [`Arc<ShapedParagraph>`].
///
/// Returns `(shaped, run_delta, cluster_delta, window_has_notdef)`, or `None` on overflow or
/// unexpected run-index mismatch.
#[allow(clippy::too_many_arguments)]
pub(super) fn splice_shaped_paragraph(
    old: &ShapedParagraph,
    win: &ShapedParagraphBuilder,
    left_seam: usize,
    old_right_seam: usize,
    win_left_seam: usize,
    win_right_seam: usize,
    new_text_len: usize,
    byte_delta: isize,
    default_style_idx: u32,
) -> Option<(Arc<ShapedParagraph>, isize, isize, bool)> {
    let new_text_len_u32 = u32::try_from(new_text_len).ok()?;
    let mid_clusters_len = win_right_seam.checked_sub(win_left_seam)?;
    let suffix_clusters_len = old.clusters.len().checked_sub(old_right_seam)?;
    let total_clusters = left_seam + mid_clusters_len + suffix_clusters_len;
    let _ = u32::try_from(total_clusters).ok()?;
    let mid_cluster_delta = left_seam as isize - win_left_seam as isize;
    let cluster_delta = total_clusters as isize - old.clusters.len() as isize;

    let old_large_glyph_lens = old.large_cluster_glyph_lens();
    let old_prefix_glyph_end = prefix_glyph_end(
        &old.runs,
        &old.clusters,
        old_large_glyph_lens,
        old.glyphs.len(),
        left_seam,
    );
    let old_suffix_glyph_start = suffix_glyph_start(
        &old.runs,
        &old.clusters,
        old_large_glyph_lens,
        old.glyphs.len(),
        old_right_seam,
    );
    let (win_mid_glyph_start, win_mid_glyph_end) = if win_left_seam < win_right_seam {
        (
            suffix_glyph_start(
                &win.runs,
                &win.clusters,
                &win.large_cluster_glyph_lens,
                win.glyphs.len(),
                win_left_seam,
            ),
            prefix_glyph_end(
                &win.runs,
                &win.clusters,
                &win.large_cluster_glyph_lens,
                win.glyphs.len(),
                win_right_seam,
            ),
        )
    } else {
        (0, 0)
    };
    let mid_glyphs_len = win_mid_glyph_end.checked_sub(win_mid_glyph_start)?;
    let suffix_glyphs_len = old.glyphs.len().checked_sub(old_suffix_glyph_start)?;
    let total_glyphs = old_prefix_glyph_end + mid_glyphs_len + suffix_glyphs_len;
    let _ = u32::try_from(total_glyphs).ok()?;
    let mid_glyph_delta = old_prefix_glyph_end as isize - win_mid_glyph_start as isize;
    let suffix_glyph_delta = (old_prefix_glyph_end + mid_glyphs_len) as isize - old_suffix_glyph_start as isize;

    // 1. Splice glyphs.
    let mut glyphs = Vec::with_capacity(total_glyphs);
    glyphs.extend_from_slice(&old.glyphs[..old_prefix_glyph_end]);
    glyphs.extend_from_slice(&win.glyphs[win_mid_glyph_start..win_mid_glyph_end]);
    glyphs.extend_from_slice(&old.glyphs[old_suffix_glyph_start..]);

    // 2. Splice clusters (shifting byte_start by byte_delta and non-inline glyph_data by glyph delta).
    let mut clusters = Vec::with_capacity(total_clusters);
    clusters.extend_from_slice(&old.clusters[..left_seam]);
    for &c in &win.clusters[win_left_seam..win_right_seam] {
        let mut nc = c;
        if !nc.is_inline_glyph() {
            nc.glyph_data = shift_u32(nc.glyph_data, mid_glyph_delta)?;
        }
        clusters.push(nc);
    }
    for &c in &old.clusters[old_right_seam..] {
        let mut nc = c;
        nc.byte_start = shift_u32(nc.byte_start, byte_delta)?;
        if !nc.is_inline_glyph() {
            nc.glyph_data = shift_u32(nc.glyph_data, suffix_glyph_delta)?;
        }
        clusters.push(nc);
    }

    // 3. Check window `.notdef` in O(window_glyphs) only when `win` may contain one.
    let mut window_has_notdef = false;
    if win.has_notdef {
        'notdef: for run in &win.runs {
            let rs = (run.cluster_start as usize).max(win_left_seam);
            let re = (run.cluster_end as usize).min(win_right_seam);
            if rs >= re || crate::is_hidden_size(run.font_size) {
                continue;
            }
            for ci in rs..re {
                let c = win.clusters[ci];
                if c.is_inline_glyph() {
                    if c.glyph_data == 0 {
                        window_has_notdef = true;
                        break 'notdef;
                    }
                } else {
                    let gl = win_cluster_glyph_len(win, ci);
                    let gs = c.glyph_data as usize;
                    if win.glyphs[gs..gs + gl].iter().any(|g| g.id == 0) {
                        window_has_notdef = true;
                        break 'notdef;
                    }
                }
            }
        }
    }

    // 4. Splice runs, preserving untouched prefix & suffix run boundaries 1:1 (never coalescing
    //    adjacent distinct-script same-face runs). Untouched runs keep their exact original
    //    `advance`; every split or coalesced run is recorded in `dirty_advances` and recomputed
    //    left-to-right once the spliced `ligature_advances` table is ready for 0-ULP parity.
    let mut emitter = RunEmitter::from_old(old, old.runs.len() + win.runs.len());
    let mut dirty_advances = DirtyAdvances::new();
    let start_ri = old.runs.partition_point(|r| (r.cluster_end as usize) <= old_right_seam);

    // 4a. Prefix runs overlapping 0..left_seam (strictly verbatim; no prefix coalescing).
    let mut split_left_ri: Option<usize> = None;
    for (ri, run) in old.runs.iter().enumerate() {
        let rs = run.cluster_start as usize;
        let re = (run.cluster_end as usize).min(left_seam);
        if rs >= left_seam {
            break;
        }
        let coords = old.run_coords(ri);
        let style_idx = old.run_style_indices.get(ri).copied().unwrap_or(0);
        if re == run.cluster_end as usize {
            emitter.push_verbatim(*run, style_idx, coords);
        } else {
            split_left_ri = Some(ri);
            let mut split = *run;
            split.byte_end = old.cluster_byte_range(re - 1).end as u32;
            split.cluster_end = re as u32;
            split.glyph_end = old_prefix_glyph_end as u32;
            let idx = emitter.runs.len();
            emitter.push_verbatim(split, style_idx, coords);
            dirty_advances.push(idx);
            break;
        }
    }

    // 4b. Middle runs from `win` overlapping win_left_seam..win_right_seam.
    let mut is_first_mid = true;
    for (ri, run) in win.runs.iter().enumerate() {
        let rs = (run.cluster_start as usize).max(win_left_seam);
        let re = (run.cluster_end as usize).min(win_right_seam);
        if rs >= re {
            continue;
        }
        let face_id = emitter.intern_face(&win.faces[run.face_id as usize]);
        let metrics_index = emitter.intern_metrics(win.font_metrics[run.metrics_index as usize]);
        let coords = win_run_coords(win, ri);
        let byte_start = win.clusters[rs].byte_start;
        let byte_end = (win.clusters[re - 1].byte_start as usize + win_cluster_byte_len(win, re - 1)) as u32;
        let new_cs = shift_u32(rs as u32, mid_cluster_delta)?;
        let new_ce = shift_u32(re as u32, mid_cluster_delta)?;
        let g_start = if rs == run.cluster_start as usize {
            run.glyph_start as usize
        } else {
            suffix_glyph_start(&win.runs, &win.clusters, &win.large_cluster_glyph_lens, win.glyphs.len(), rs)
        };
        let g_end = if re == run.cluster_end as usize {
            run.glyph_end as usize
        } else {
            prefix_glyph_end(&win.runs, &win.clusters, &win.large_cluster_glyph_lens, win.glyphs.len(), re)
        };
        let is_split = rs != run.cluster_start as usize || re != run.cluster_end as usize;
        let mut nr = *run;
        nr.byte_start = byte_start;
        nr.byte_end = byte_end;
        nr.cluster_start = new_cs;
        nr.cluster_end = new_ce;
        nr.glyph_start = shift_u32(g_start as u32, mid_glyph_delta)?;
        nr.glyph_end = shift_u32(g_end as u32, mid_glyph_delta)?;
        nr.face_id = face_id;
        nr.metrics_index = metrics_index;
        if is_first_mid && split_left_ri.is_some() {
            if let Some((idx, coalesced)) = emitter.push_or_coalesce(nr, default_style_idx, coords)
                && (coalesced || is_split)
            {
                dirty_advances.push(idx);
            }
        } else {
            let idx = emitter.runs.len();
            emitter.push_verbatim(nr, default_style_idx, coords);
            if is_split {
                dirty_advances.push(idx);
            }
        }
        is_first_mid = false;
    }

    // 4c. Suffix runs from `old` overlapping old_right_seam..old.clusters.len().
    let mut old_first_suffix_ri: Option<usize> = None;
    let mut new_first_suffix_ri: Option<usize> = None;
    for (ri, run) in old.runs.iter().enumerate().skip(start_ri) {
        let rs = (run.cluster_start as usize).max(old_right_seam);
        let re = run.cluster_end as usize;
        if rs >= re {
            continue;
        }
        let coords = old.run_coords(ri);
        let style_idx = old.run_style_indices.get(ri).copied().unwrap_or(0);
        let mut nr = *run;
        nr.cluster_start = shift_u32(rs as u32, cluster_delta)?;
        nr.cluster_end = shift_u32(re as u32, cluster_delta)?;
        if rs == run.cluster_start as usize {
            nr.byte_start = shift_u32(run.byte_start, byte_delta)?;
            nr.byte_end = shift_u32(run.byte_end, byte_delta)?;
            nr.glyph_start = shift_u32(run.glyph_start, suffix_glyph_delta)?;
            nr.glyph_end = shift_u32(run.glyph_end, suffix_glyph_delta)?;
            emitter.push_verbatim(nr, style_idx, coords);
        } else {
            nr.byte_start = shift_u32(old.clusters[rs].byte_start, byte_delta)?;
            nr.byte_end = shift_u32(run.byte_end, byte_delta)?;
            nr.glyph_start = shift_u32(old_suffix_glyph_start as u32, suffix_glyph_delta)?;
            nr.glyph_end = shift_u32(run.glyph_end, suffix_glyph_delta)?;
            if let Some((idx, _)) = emitter.push_or_coalesce(nr, style_idx, coords) {
                dirty_advances.push(idx);
            }
        }
        if old_first_suffix_ri.is_none() {
            old_first_suffix_ri = Some(ri);
            new_first_suffix_ri = Some(emitter.runs.len() - 1);
        }
    }

    let run_delta = emitter.runs.len() as isize - old.runs.len() as isize;
    if let (Some(old_ri), Some(new_ri)) = (old_first_suffix_ri, new_first_suffix_ri)
        && new_ri as isize - old_ri as isize != run_delta
    {
        return None;
    }

    // 5. Splice cluster_style_indices (empty if old had none).
    let old_csi = old.cluster_style_indices();
    let cluster_style_indices: Vec<u32> = if old_csi.is_empty() {
        Vec::new()
    } else {
        let mut csi = Vec::with_capacity(total_clusters);
        csi.extend_from_slice(&old_csi[..left_seam]);
        csi.resize(left_seam + mid_clusters_len, default_style_idx);
        csi.extend_from_slice(&old_csi[old_right_seam..]);
        csi
    };

    // 6. Splice sparse sorted tables (`ligature_advances`, `large_cluster_byte_lens`,
    //    `large_cluster_glyph_lens`, `l1_resettable_clusters`).
    let ligature_advances = splice_pair_table(
        old.ligature_advances(),
        &win.ligature_advances,
        left_seam as u32,
        old_right_seam as u32,
        win_left_seam as u32,
        win_right_seam as u32,
        mid_cluster_delta,
        cluster_delta,
    )?;
    let large_cluster_byte_lens = splice_pair_table(
        old.large_cluster_byte_lens(),
        &win.large_cluster_byte_lens,
        left_seam as u32,
        old_right_seam as u32,
        win_left_seam as u32,
        win_right_seam as u32,
        mid_cluster_delta,
        cluster_delta,
    )?;
    let large_cluster_glyph_lens = splice_pair_table(
        old_large_glyph_lens,
        &win.large_cluster_glyph_lens,
        left_seam as u32,
        old_right_seam as u32,
        win_left_seam as u32,
        win_right_seam as u32,
        mid_cluster_delta,
        cluster_delta,
    )?;
    let l1_resettable_clusters = splice_l1_table(
        old.l1_resettable_clusters(),
        &win.l1_resettable_clusters,
        left_seam as u32,
        old_right_seam as u32,
        win_left_seam as u32,
        win_right_seam as u32,
        mid_cluster_delta,
        cluster_delta,
    )?;

    // Recompute every split/coalesced run's advance in exact left-to-right `Shaper` order
    // (0-ULP parity with `emit_harfrust_slice` / `emit_clean_ascii_slice`); untouched runs retain
    // their original `advance` verbatim.
    for &idx in dirty_advances.as_slice() {
        let r = &mut emitter.runs[idx];
        r.advance = sum_cluster_advances(
            &clusters,
            &ligature_advances,
            r.cluster_start as usize,
            r.cluster_end as usize,
        );
    }

    let logical_items: Vec<LogicalItem> = (0..emitter.runs.len() as u32)
        .map(LogicalItem::TextRun)
        .collect();

    let shaped = Arc::new(ShapedParagraph {
        text_len: new_text_len_u32,
        base_level: old.base_level,
        quantize: old.quantize,
        has_notdef: old.has_notdef || win.has_notdef,
        runs: emitter.runs,
        clusters,
        glyphs,
        faces: emitter.faces,
        font_metrics: emitter.font_metrics,
        normalized_coords: emitter.normalized_coords,
        span_metrics: old.span_metrics.clone(),
        span_flags: old.span_flags.clone(),
        style_span_ids: old.style_span_ids.clone(),
        run_style_indices: emitter.run_style_indices,
        para_base_levels: Vec::new(),
        isolate_events: Vec::new(),
        inline_boxes: Vec::new(),
        logical_items,
        rare: ShapedRare {
            cluster_style_indices,
            ligature_advances,
            large_cluster_byte_lens,
            large_cluster_glyph_lens,
            large_run_coords: emitter.large_run_coords,
            l1_resettable_clusters,
        }
        .into_non_empty_box(),
    });

    Some((shaped, run_delta, cluster_delta, window_has_notdef))
}

#[allow(clippy::too_many_arguments)]
fn splice_pair_table<T: Copy>(
    old: &[(u32, T)],
    win: &[(u32, T)],
    left_seam: u32,
    old_right_seam: u32,
    win_left_seam: u32,
    win_right_seam: u32,
    mid_delta: isize,
    suffix_delta: isize,
) -> Option<Vec<(u32, T)>> {
    if old.is_empty() && win.is_empty() {
        return Some(Vec::new());
    }
    let old_pre = old.partition_point(|&(c, _)| c < left_seam);
    let old_suf = old.partition_point(|&(c, _)| c < old_right_seam);
    let win_lo = win.partition_point(|&(c, _)| c < win_left_seam);
    let win_hi = win.partition_point(|&(c, _)| c < win_right_seam);
    let mut out = Vec::with_capacity(old_pre + (win_hi - win_lo) + (old.len() - old_suf));
    out.extend_from_slice(&old[..old_pre]);
    for &(c, v) in &win[win_lo..win_hi] {
        out.push((shift_u32(c, mid_delta)?, v));
    }
    for &(c, v) in &old[old_suf..] {
        out.push((shift_u32(c, suffix_delta)?, v));
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn splice_l1_table(
    old: &[u32],
    win: &[u32],
    left_seam: u32,
    old_right_seam: u32,
    win_left_seam: u32,
    win_right_seam: u32,
    mid_delta: isize,
    suffix_delta: isize,
) -> Option<Vec<u32>> {
    if old.is_empty() && win.is_empty() {
        return Some(Vec::new());
    }
    let idx_of = |e: u32| e & L1_ENTRY_INDEX_MASK;
    let old_pre = old.partition_point(|&e| idx_of(e) < left_seam);
    let old_suf = old.partition_point(|&e| idx_of(e) < old_right_seam);
    let win_lo = win.partition_point(|&e| idx_of(e) < win_left_seam);
    let win_hi = win.partition_point(|&e| idx_of(e) < win_right_seam);
    let mut out = Vec::with_capacity(old_pre + (win_hi - win_lo) + (old.len() - old_suf));
    out.extend_from_slice(&old[..old_pre]);
    for &e in &win[win_lo..win_hi] {
        let shifted = shift_u32(idx_of(e), mid_delta)?;
        if shifted > L1_ENTRY_INDEX_MASK {
            return None;
        }
        out.push(shifted | (e & L1_ENTRY_X9_BIT));
    }
    for &e in &old[old_suf..] {
        let shifted = shift_u32(idx_of(e), suffix_delta)?;
        if shifted > L1_ENTRY_INDEX_MASK {
            return None;
        }
        out.push(shifted | (e & L1_ENTRY_X9_BIT));
    }
    Some(out)
}