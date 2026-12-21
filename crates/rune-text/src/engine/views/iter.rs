//! Zero-allocation iterators over [`super::LineView`], [`super::GlyphRunView`],
//! [`super::RunView`], and [`super::ClusterView`].

#![forbid(unsafe_code)]

use super::super::breaker::BrokenParagraph;
use super::super::shaped::{Glyph, ShapedParagraph};
use super::super::BidiLevel;
use super::{ClusterView, LineView, RunView, VisualClusterItem, cluster_justify_extra};

/// Zero-allocation iterator yielding deduplicated line-local [`RunView`]s on a line.
#[derive(Clone, Copy)]
pub struct LineRuns<'a> {
    pub(super) broken: &'a BrokenParagraph,
    pub(super) line_index: usize,
    pub(super) line_start: usize,
    pub(super) abs_cur: usize,
    pub(super) abs_end: usize,
    pub(super) x_origin: f32,
    pub(super) j_amt: f32,
    pub(super) j_end: u32,
}

impl<'a> Iterator for LineRuns<'a> {
    type Item = RunView<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.abs_cur < self.abs_end {
            let item = self.broken.items[self.abs_cur];
            let first_rel = self.abs_cur - self.line_start;
            self.abs_cur += 1;
            if item.is_inline_box() {
                continue;
            }
            let first_sl = self.broken.glyph_slices[item.index as usize];
            let run_idx = first_sl.run_index;
            let item_level = item.bidi_level();
            let (mut cs, mut ce) = (first_sl.cluster_start, first_sl.cluster_end);
            while self.abs_cur < self.abs_end {
                let next_it = self.broken.items[self.abs_cur];
                if next_it.is_inline_box() || next_it.bidi_level() != item_level {
                    break;
                }
                let next_sl = self.broken.glyph_slices[next_it.index as usize];
                if next_sl.run_index != run_idx {
                    break;
                }
                cs = cs.min(next_sl.cluster_start);
                ce = ce.max(next_sl.cluster_end);
                self.abs_cur += 1;
            }
            let j_shift = justify_shift_before_pos(self.broken, self.line_index, first_rel);
            return Some(RunView {
                shaped: &self.broken.shaped,
                run_index: run_idx as usize,
                cluster_start: cs,
                cluster_end: ce,
                offset: self.x_origin + item.x + j_shift,
                bidi_level: item_level,
                j_amt: self.j_amt,
                j_end: self.j_end,
            });
        }
        None
    }
}

/// Zero-allocation `Copy` iterator over a line's clusters in visual left-to-right order.
#[derive(Clone, Copy)]
pub struct LineVisualClusters<'a> {
    pub(super) broken: &'a BrokenParagraph,
    pub(super) abs_cur: usize,
    pub(super) abs_end: usize,
    pub(super) x: f32,
    pub(super) j_amt: f32,
    pub(super) j_end: u32,
    pub(super) run_index: usize,
    pub(super) bidi_level: BidiLevel,
    pub(super) cl_cur: usize,
    pub(super) cl_end: usize,
}

impl<'a> Iterator for LineVisualClusters<'a> {
    type Item = VisualClusterItem<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let shaped = &self.broken.shaped;
        loop {
            if self.cl_cur < self.cl_end {
                let ci = if self.bidi_level.is_rtl() {
                    self.cl_end -= 1;
                    self.cl_end
                } else {
                    let i = self.cl_cur;
                    self.cl_cur += 1;
                    i
                };
                let adv = shaped.clusters[ci].advance + cluster_justify_extra(shaped, ci, self.j_amt, self.j_end);
                let x0 = self.x;
                let x1 = x0 + adv;
                self.x = x1;
                return Some(VisualClusterItem {
                    cluster: ClusterView {
                        shaped,
                        run_index: self.run_index,
                        cluster_index: ci,
                        bidi_level: self.bidi_level,
                        j_amt: self.j_amt,
                        j_end: self.j_end,
                    },
                    x0,
                    x1,
                });
            }
            if self.abs_cur >= self.abs_end {
                return None;
            }
            let item = self.broken.items[self.abs_cur];
            self.abs_cur += 1;
            if item.is_inline_box() {
                self.x += item.advance;
                continue;
            }
            let sl = self.broken.glyph_slices[item.index as usize];
            self.run_index = sl.run_index as usize;
            self.bidi_level = item.bidi_level();
            self.cl_cur = sl.cluster_start as usize;
            self.cl_end = sl.cluster_end as usize;
        }
    }
}

/// Zero-allocation iterator over a slice's clusters in visual left-to-right order.
#[derive(Clone, Copy)]
pub struct VisualRunClusters<'a> {
    pub(super) shaped: &'a ShapedParagraph,
    pub(super) run_index: usize,
    pub(super) bidi_level: BidiLevel,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) j_amt: f32,
    pub(super) j_end: u32,
}

impl<'a> Iterator for VisualRunClusters<'a> {
    type Item = ClusterView<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.start >= self.end {
            return None;
        }
        let cluster_index = if self.bidi_level.is_rtl() {
            self.end -= 1;
            self.end
        } else {
            let i = self.start;
            self.start += 1;
            i
        };
        Some(ClusterView {
            shaped: self.shaped,
            run_index: self.run_index,
            cluster_index,
            bidi_level: self.bidi_level,
            j_amt: self.j_amt,
            j_end: self.j_end,
        })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.end.saturating_sub(self.start);
        (n, Some(n))
    }
}

impl ExactSizeIterator for VisualRunClusters<'_> {}

/// Zero-allocation iterator over a [`GlyphRunView`]'s glyphs (relative `x`, `y`, justified `advance`).
#[derive(Clone, Copy)]
pub struct RunGlyphs<'a> {
    pub(super) shaped: &'a ShapedParagraph,
    pub(super) is_rtl: bool,
    pub(super) run_end: usize,
    pub(super) cur_start: usize,
    pub(super) cur_end: usize,
    pub(super) j_amt: f32,
    pub(super) j_end: u32,
    pub(super) sub_start: usize,
    pub(super) sub_end: usize,
    pub(super) sub_j_extra: f32,
}

impl Iterator for RunGlyphs<'_> {
    type Item = Glyph;

    fn next(&mut self) -> Option<Glyph> {
        loop {
            if self.sub_start < self.sub_end {
                let g = self.shaped.glyphs[self.sub_start];
                self.sub_start += 1;
                let extra = if self.sub_start == self.sub_end { self.sub_j_extra } else { 0.0 };
                return Some(Glyph { id: g.id, x: g.x, y: g.y, advance: g.advance + extra });
            }
            if self.cur_start >= self.cur_end {
                return None;
            }
            let ci = if self.is_rtl {
                self.cur_end -= 1;
                self.cur_end
            } else {
                let i = self.cur_start;
                self.cur_start += 1;
                i
            };
            let c = self.shaped.clusters[ci];
            if c.is_ligature_cont() {
                continue;
            }
            let mut atom_end = ci + 1;
            while atom_end < self.run_end && self.shaped.clusters[atom_end].is_ligature_cont() {
                atom_end += 1;
            }
            let j_extra = if self.j_amt != 0.0 && c.is_space_or_nbsp() && (atom_end as u32) <= self.j_end {
                self.j_amt
            } else {
                0.0
            };
            if c.is_inline_glyph() {
                let adv = self.shaped.atom_raw_advance(ci, atom_end) + j_extra;
                return Some(Glyph { id: c.glyph_data, x: 0.0, y: 0.0, advance: adv });
            }
            let gs = c.glyph_data as usize;
            let gl = self.shaped.cluster_glyph_len(ci);
            if gl > 0 {
                self.sub_start = gs;
                self.sub_end = gs + gl;
                self.sub_j_extra = j_extra;
            }
        }
    }
}

/// Zero-allocation iterator over a [`GlyphRunView`]'s positioned glyphs (absolute `x`, `y`),
/// preserving exact LTR and RTL placement for ligatures split across style slices.
#[derive(Clone, Copy)]
pub struct PositionedRunGlyphs<'a> {
    pub(super) shaped: &'a ShapedParagraph,
    pub(super) is_rtl: bool,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) run_end: usize,
    pub(super) cursor: usize,
    pub(super) x: f32,
    pub(super) baseline: f32,
    pub(super) j_amt: f32,
    pub(super) j_end: u32,
    pub(super) sub_start: usize,
    pub(super) sub_end: usize,
    pub(super) sub_gx: f32,
    pub(super) sub_j_extra: f32,
    pub(super) sub_update_x: bool,
}

impl PositionedRunGlyphs<'_> {
    /// Advances the iterator, returning `(pen_x, relative_glyph)` with exact LTR/RTL
    /// split-ligature pen positioning (`pen_x`) and glyph-local `(x, y, advance)`.
    #[inline]
    pub fn next_with_pen(&mut self) -> Option<(f32, Glyph)> {
        if self.sub_start >= self.sub_end && !self.is_rtl && self.j_amt == 0.0 {
            let ci = self.cursor;
            if ci >= self.end {
                return None;
            }
            let c = self.shaped.clusters[ci];
            let next = ci + 1;
            if c.is_inline_glyph()
                && !c.is_ligature_cont()
                && (next >= self.run_end || !self.shaped.clusters[next].is_ligature_cont())
            {
                let adv = c.advance + 0.0; // matches `+ j_extra` (`-0.0` -> `+0.0`)
                let gx = self.x;
                self.cursor = next;
                self.x += adv;
                return Some((gx, Glyph { id: c.glyph_data, x: 0.0, y: 0.0, advance: adv }));
            }
        }
        self.next_with_pen_slow()
    }

    #[inline(never)]
    fn next_with_pen_slow(&mut self) -> Option<(f32, Glyph)> {
        loop {
            if self.sub_start < self.sub_end {
                let g = self.shaped.glyphs[self.sub_start];
                self.sub_start += 1;
                let extra = if self.sub_start == self.sub_end { self.sub_j_extra } else { 0.0 };
                let adv = g.advance + extra;
                let gx = self.sub_gx;
                self.sub_gx += adv;
                if self.sub_update_x {
                    self.x = self.sub_gx;
                }
                return Some((gx, Glyph { id: g.id, x: g.x, y: g.y, advance: adv }));
            }

            if !self.is_rtl {
                if self.cursor >= self.end {
                    return None;
                }
                let ci = self.cursor;
                let c = self.shaped.clusters[ci];
                if c.is_ligature_cont() {
                    self.x += c.advance;
                    self.cursor += 1;
                    continue;
                }
                let mut full_atom_end = ci + 1;
                while full_atom_end < self.run_end && self.shaped.clusters[full_atom_end].is_ligature_cont() {
                    full_atom_end += 1;
                }
                let j_extra = if self.j_amt != 0.0
                    && c.is_space_or_nbsp()
                    && (full_atom_end as u32) <= self.j_end
                {
                    self.j_amt
                } else {
                    0.0
                };
                let full_adv = self.shaped.atom_raw_advance(ci, full_atom_end) + j_extra;
                let gx = self.x;
                let is_complete = full_atom_end <= self.end;
                if is_complete {
                    self.cursor = full_atom_end;
                } else {
                    let mut slice_share = 0.0_f32;
                    for cl in &self.shaped.clusters[ci..self.end] {
                        slice_share += cl.advance;
                    }
                    self.x += slice_share + j_extra;
                    self.cursor = self.end;
                }
                if c.is_inline_glyph() {
                    if is_complete {
                        self.x += full_adv;
                    }
                    return Some((gx, Glyph { id: c.glyph_data, x: 0.0, y: 0.0, advance: full_adv }));
                }
                let gs = c.glyph_data as usize;
                let gl = self.shaped.cluster_glyph_len(ci);
                if gl > 0 {
                    self.sub_start = gs;
                    self.sub_end = gs + gl;
                    self.sub_gx = gx;
                    self.sub_j_extra = j_extra;
                    self.sub_update_x = is_complete;
                } else if is_complete {
                    self.x += full_adv;
                }
            } else {
                if self.cursor <= self.start {
                    return None;
                }
                let mut ci = self.cursor - 1;
                while ci > self.start && self.shaped.clusters[ci].is_ligature_cont() {
                    ci -= 1;
                }
                let c = self.shaped.clusters[ci];
                if c.is_ligature_cont() {
                    for cl in &self.shaped.clusters[self.start..self.cursor] {
                        self.x += cl.advance;
                    }
                    self.cursor = self.start;
                    return None;
                }
                let mut full_atom_end = ci + 1;
                while full_atom_end < self.run_end && self.shaped.clusters[full_atom_end].is_ligature_cont() {
                    full_atom_end += 1;
                }
                let j_extra = if self.j_amt != 0.0
                    && c.is_space_or_nbsp()
                    && (full_atom_end as u32) <= self.j_end
                {
                    self.j_amt
                } else {
                    0.0
                };
                let full_adv = self.shaped.atom_raw_advance(ci, full_atom_end) + j_extra;
                let is_complete = full_atom_end <= self.end;
                let gx = if is_complete {
                    self.x
                } else {
                    let mut outside_left = 0.0_f32;
                    for cl in &self.shaped.clusters[self.end..full_atom_end] {
                        outside_left += cl.advance;
                    }
                    let mut inside = 0.0_f32;
                    for cl in &self.shaped.clusters[ci..self.end] {
                        inside += cl.advance;
                    }
                    let origin = self.x - outside_left;
                    self.x += inside + j_extra;
                    origin
                };
                self.cursor = ci;
                if c.is_inline_glyph() {
                    if is_complete {
                        self.x += full_adv;
                    }
                    return Some((gx, Glyph { id: c.glyph_data, x: 0.0, y: 0.0, advance: full_adv }));
                }
                let gs = c.glyph_data as usize;
                let gl = self.shaped.cluster_glyph_len(ci);
                if gl > 0 {
                    self.sub_start = gs;
                    self.sub_end = gs + gl;
                    self.sub_gx = gx;
                    self.sub_j_extra = j_extra;
                    self.sub_update_x = is_complete;
                } else if is_complete {
                    self.x += full_adv;
                }
            }
        }
    }
}

impl Iterator for PositionedRunGlyphs<'_> {
    type Item = Glyph;

    #[inline]
    fn next(&mut self) -> Option<Glyph> {
        let (gx, g) = self.next_with_pen()?;
        Some(Glyph { id: g.id, x: gx + g.x, y: self.baseline + g.y, advance: g.advance })
    }
}

pub(super) fn justify_shift_before_pos(broken: &BrokenParagraph, line_index: usize, rel_pos: usize) -> f32 {
    let Some(extra) = broken.line(line_index).and_then(LineView::extra) else { return 0.0 };
    if extra.justify_per_gap == 0.0 || rel_pos == 0 { return 0.0; }
    let range = broken.line_item_range(line_index);
    let total_clusters = broken.shaped.clusters.len();
    let mut shift = 0.0_f32;
    for &it in &broken.items[range.start..range.start + rel_pos] {
        if !it.is_inline_box() {
            let sl = broken.glyph_slices[it.index as usize];
            let sl_end = sl.cluster_end as usize;
            let mut ci = sl.cluster_start as usize;
            while ci < sl_end {
                if broken.shaped.clusters[ci].is_ligature_cont() {
                    ci += 1;
                    continue;
                }
                let mut atom_end = ci + 1;
                while atom_end < total_clusters && broken.shaped.clusters[atom_end].is_ligature_cont() {
                    atom_end += 1;
                }
                if broken.shaped.clusters[ci].is_space_or_nbsp() && (atom_end as u32) <= extra.justify_end_cluster {
                    shift += extra.justify_per_gap;
                }
                ci = atom_end.min(sl_end);
            }
        }
    }
    shift
}

pub(super) fn justify_shift_at_byte(broken: &BrokenParagraph, line_index: usize, byte: usize) -> f32 {
    let Some(extra) = broken.line(line_index).and_then(LineView::extra) else { return 0.0 };
    if extra.justify_per_gap == 0.0 { return 0.0; }
    let range = broken.line_item_range(line_index);
    let shaped = &broken.shaped;
    let total_clusters = shaped.clusters.len();
    let mut shift = 0.0_f32;
    let mut found_shift: Option<f32> = None;
    let mut best_after: Option<(usize, f32)> = None;
    for &it in &broken.items[range] {
        if it.is_inline_box() {
            let ib = shaped.inline_boxes[it.index as usize].inline_box;
            if !ib.is_transparent_overlay() && ib.index == byte {
                return shift;
            }
            continue;
        }
        let sl = broken.glyph_slices[it.index as usize];
        let sl_start = sl.cluster_start as usize;
        let sl_end = sl.cluster_end as usize;
        if sl_start >= sl_end { continue; }
        let rtl = it.bidi_level().is_rtl();
        let mut item_total = 0.0_f32;
        let mut before_in_item = 0.0_f32;
        let mut hit_in_item = false;
        let mut ci = sl_start;
        while ci < sl_end {
            if shaped.clusters[ci].is_ligature_cont() {
                ci += 1;
                continue;
            }
            let mut atom_end = ci + 1;
            while atom_end < total_clusters && shaped.clusters[atom_end].is_ligature_cont() {
                atom_end += 1;
            }
            let atom_start_b = shaped.cluster_byte_range(ci).start;
            let atom_end_b = shaped.cluster_byte_range(atom_end.min(sl_end) - 1).end;
            let is_gap = shaped.clusters[ci].is_space_or_nbsp() && (atom_end as u32) <= extra.justify_end_cluster;
            if byte >= atom_start_b && byte < atom_end_b {
                hit_in_item = true;
                if !rtl {
                    before_in_item = item_total;
                }
            }
            if is_gap {
                item_total += extra.justify_per_gap;
                if rtl && atom_start_b >= byte {
                    before_in_item += extra.justify_per_gap;
                }
            }
            ci = atom_end.min(sl_end);
        }
        if hit_in_item {
            found_shift = Some(shift + before_in_item);
            break;
        }
        let last_end = shaped.cluster_byte_range(sl_end - 1).end;
        if last_end <= byte && best_after.is_none_or(|(pe, _)| last_end >= pe) {
            best_after = Some((last_end, if rtl { shift } else { shift + item_total }));
        }
        shift += item_total;
    }
    found_shift.or_else(|| best_after.map(|(_, s)| s)).unwrap_or(0.0)
}

/// Zero-allocation iterator over a single [`ClusterView`]'s glyphs.
#[derive(Clone, Copy)]
pub struct ClusterGlyphs<'a> {
    pub(super) shaped: &'a ShapedParagraph,
    pub(super) inline: Option<Glyph>,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) j_extra: f32,
}

impl Iterator for ClusterGlyphs<'_> {
    type Item = Glyph;

    #[inline]
    fn next(&mut self) -> Option<Glyph> {
        if let Some(g) = self.inline.take() {
            return Some(g);
        }
        if self.start >= self.end {
            return None;
        }
        let mut g = self.shaped.glyphs[self.start];
        self.start += 1;
        if self.start == self.end {
            g.advance += self.j_extra;
        }
        Some(g)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = usize::from(self.inline.is_some()) + self.end.saturating_sub(self.start);
        (n, Some(n))
    }
}

impl ExactSizeIterator for ClusterGlyphs<'_> {}
