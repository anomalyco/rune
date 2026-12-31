//! Inline `BrokenParagraph` glyph-mask replay (`SIMP-3`), replacing the out-of-band `GlyphCache`.
//!
//! Each `BrokenParagraph` with `<= 32,768` visible glyphs carries its `16 B` [`BrokenGlyph`] pen
//! geometry, `8 B` `Cell<PackedMask>` atlas-mask slots, and `104 B` `Cell<MaskEpochStamp>` in a lazily boxed cache.
//! Warm frames replay directly out of `BrokenParagraph` with zero `HashMap` lookups, zero `Weak`
//! handles, and 0-ULP parity with [`TextSystem::glyphs_in_lines`].

use std::cell::Cell;
use std::collections::VecDeque;
use std::ops::Range;

use super::first_line_in_band;
use crate::atlas::place::{Face, Placed, ResolvedAtlasRun, RunPlacePlan, atlas_quad};
use crate::engine::breaker::{
    MASK_COLOR, MASK_EMPTY, MASK_PLACED, MaskEpochStamp, PackedMask,
};
use crate::*;

#[inline]
fn active_inks(raster: &raster::RasterState, skia: bool) -> &[u8] {
    if skia { raster.windows.inks() } else { raster.apple.inks() }
}

#[inline]
fn copy_page_gens(atlas: &Atlas) -> [u64; 8] {
    let mut out = [0u64; 8];
    let cur = atlas.page_gens();
    out[..cur.len()].copy_from_slice(&cur);
    out
}

const ZOOM_MASK_MAX_ENTRIES: usize = 1024;
const ZOOM_MASK_MAX_BYTES: usize = 2 * 1024 * 1024;
const ZOOM_MASK_MAX_ENTRY_BYTES: usize = 64 * 1024;

struct SavedZoomMasks {
    stamp: MaskEpochStamp,
    masks: Box<[PackedMask]>,
    seq: u64,
}

#[inline]
fn zoom_entry_bytes(len: usize) -> usize {
    std::mem::size_of::<SavedZoomMasks>()
        .saturating_add(len.saturating_mul(std::mem::size_of::<PackedMask>()))
}

/// Byte- and entry-bounded cache of inline [`PackedMask`] slices and their [`MaskEpochStamp`]s
/// keyed by `(LayoutId, k_bits)` so live zoom switching between adjacent raster scales neither
/// bypasses frame 1 nor re-probes `Atlas::map` on frame 2 or on reversal.
#[derive(Default)]
pub(crate) struct ZoomMaskCache {
    entries: rune_core::HashMap<(u64, u32), SavedZoomMasks>,
    order: VecDeque<((u64, u32), u64)>,
    bytes: usize,
    seq: u64,
}

impl ZoomMaskCache {
    fn save(&mut self, layout_id: u64, stamp: MaskEpochStamp, masks: &[Cell<PackedMask>]) {
        if masks.is_empty() {
            return;
        }
        let cost = zoom_entry_bytes(masks.len());
        if cost > ZOOM_MASK_MAX_ENTRY_BYTES {
            return;
        }
        let key = (layout_id, stamp.k_bits);
        if let Some(old) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(zoom_entry_bytes(old.masks.len()));
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= ZOOM_MASK_MAX_ENTRIES
                || self.bytes.saturating_add(cost) > ZOOM_MASK_MAX_BYTES)
        {
            let Some((ek, eseq)) = self.order.pop_front() else {
                self.entries.clear();
                self.bytes = 0;
                break;
            };
            if self.entries.get(&ek).is_some_and(|e| e.seq == eseq)
                && let Some(evicted) = self.entries.remove(&ek)
            {
                self.bytes = self.bytes.saturating_sub(zoom_entry_bytes(evicted.masks.len()));
            }
        }
        if self.order.len() > ZOOM_MASK_MAX_ENTRIES * 2 {
            let entries = &self.entries;
            self.order.retain(|&(k, s)| entries.get(&k).is_some_and(|e| e.seq == s));
        }
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let boxed: Box<[PackedMask]> = masks.iter().map(Cell::get).collect();
        self.entries.insert(key, SavedZoomMasks { stamp, masks: boxed, seq });
        self.order.push_back((key, seq));
        self.bytes = self.bytes.saturating_add(cost);
    }

    fn take(&mut self, layout_id: u64, k_bits: u32) -> Option<SavedZoomMasks> {
        let entry = self.entries.remove(&(layout_id, k_bits))?;
        self.bytes = self.bytes.saturating_sub(zoom_entry_bytes(entry.masks.len()));
        Some(entry)
    }

    pub(crate) fn clear(&mut self) {
        if self.entries.is_empty() && self.order.is_empty() {
            return;
        }
        self.entries = rune_core::HashMap::default();
        self.order = VecDeque::new();
        self.bytes = 0;
    }
}

impl TextSystem {
    /// [`Self::glyphs_in_band`] using inline [`BrokenParagraph`] glyph-mask slots so unchanged
    /// paragraphs replay bit-for-bit without re-walking clusters or hashing `Atlas::map`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_in_band_cached(
        &mut self,
        layout: &Rc<BrokenParagraph>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        band: Range<f32>,
        out: &mut Vec<GlyphQuad>,
    ) {
        let lo = first_line_in_band(layout, band.start);
        let mut hi = lo;
        while layout
            .get(hi)
            .is_some_and(|l| l.metrics().block_min_coord <= band.end)
        {
            hi += 1;
        }
        self.glyphs_in_lines_cached(layout, lo..hi, origin, k, bytes, out);
    }

    /// Like [`Self::glyphs_in_band_cached`], emitting only the visual lines in `line_range`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_in_lines_cached(
        &mut self,
        layout: &Rc<BrokenParagraph>,
        line_range: Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        out: &mut Vec<GlyphQuad>,
    ) {
        let end = line_range.end.min(layout.len());
        let start = line_range.start.min(end);
        if start >= end {
            return;
        }
        if self.raster.glyph_effect.is_some() || self.raster.emit == outline::Emit::Outline || self.calibrate_baseline {
            return self.glyphs_in_lines(layout, start..end, origin, k, bytes, out);
        }
        let (inline, inline_delta) = layout.borrow_inline_glyphs(&mut self.cluster_scratch);
        if inline_delta != 0
            && !self.layouts.note_stage2_delta(layout, inline_delta)
            && !self.grid_layouts.note_stage2_delta(layout, inline_delta)
        {
            self.layouts.adjust_tracker_delta(layout, inline_delta as i64);
        }
        let Some(inline) = inline else {
            return self.glyphs_in_lines(layout, start..end, origin, k, bytes, out);
        };

        let skia = self.direct_write();
        let apple = self.glyph_key_tag(skia);
        let owner_id = self.atlas.owner_id;
        let k_bits = k.to_bits();
        let frame = self.frame_counter;

        let mut stamp = inline.mask_stamp.get();
        if stamp.owner_id == owner_id
            && stamp.k_bits != 0
            && stamp.k_bits != k_bits
            && stamp.apple == apple
        {
            // Two scales drawn in the same frame: keep the primary scale's inline slots intact.
            if stamp.last_k_frame == frame {
                drop(inline);
                return self.glyphs_in_lines(layout, start..end, origin, k, bytes, out);
            }
            if let Some(lid) = crate::layout::id::of(layout) {
                let slots = inline.glyph_masks.as_slice();
                self.zoom_masks.save(lid, stamp, slots);
                if let Some(saved) = self.zoom_masks.take(lid, k_bits)
                    && saved.stamp.owner_id == owner_id
                    && saved.stamp.apple == apple
                    && saved.masks.len() == slots.len()
                {
                    for (dst, &src) in slots.iter().zip(saved.masks.iter()) {
                        dst.set(src);
                    }
                    stamp = saved.stamp;
                }
            } else if frame.wrapping_sub(stamp.last_k_frame) <= 1 {
                drop(inline);
                return self.glyphs_in_lines(layout, start..end, origin, k, bytes, out);
            }
        }

        let masks = inline.glyph_masks.as_slice();
        if stamp.owner_id != owner_id || stamp.k_bits != k_bits || stamp.apple != apple {
            if stamp.owner_id != 0 {
                for slot in masks {
                    slot.set(PackedMask::UNKNOWN);
                }
            }
            stamp = MaskEpochStamp {
                page_gens: copy_page_gens(&self.atlas),
                owner_id,
                atlas_clock: self.atlas.clock,
                global_clock: self.atlas.global_clock(),
                color_epoch: self.raster.color_epoch,
                k_bits,
                last_k_frame: frame,
                apple,
                page_mask: 0,
            };
        } else {
            stamp.last_k_frame = frame;
            if stamp.color_epoch != self.raster.color_epoch {
                stamp.color_epoch = self.raster.color_epoch;
                for slot in masks {
                    if slot.get().state() == MASK_COLOR {
                        slot.set(PackedMask::UNKNOWN);
                    }
                }
            }
            if stamp.atlas_clock != self.atlas.clock {
                invalidate_stale_pages(&mut stamp, masks, &self.atlas);
            }
        }

        let quarters = self.quarter_pens();
        let glide = self.raster.glide;
        let has_ink_spans = !self.raster.ink_spans.is_empty();
        // `RasterState::windows`/`apple` ink tables stay invariant across replay; re-borrow `inks`
        // only after `&mut self` calls (`prewarm_platform_glyphs`, `touch_color_glyph`, `push_glyph`).
        let mut inks = active_inks(&self.raster, skia);
        let bucket0 = inks.first().copied().unwrap_or(0);
        let glyphs = inline.broken_glyphs.as_slice();
        let runs = inline.broken_runs.as_slice();
        let shaped = &layout.shaped;
        let mut cursor = 0usize;

        for li in start..end {
            let (g_start, g_end) = inline.line_glyph_ranges[li];
            let g_start_u = g_start as usize;
            let g_end_u = g_end as usize;
            if g_start_u >= g_end_u {
                continue;
            }
            #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
            if self.raster.glyph_effect.is_none() {
                let mut gi = g_start_u;
                while gi < g_end_u {
                    let rm_idx = glyphs[gi].run_meta;
                    let meta = runs[rm_idx as usize];
                    let srun = &shaped.runs[meta.run_index as usize];
                    let sf = &shaped.faces[srun.face_id as usize];
                    if crate::fonts::WEB_PLATFORM_TEXT || crate::fonts::platform_face::is_blob(sf.blob.id()) {
                        let face = Face {
                            font: crate::fonts::blob::FontData::new(sf.blob.clone(), sf.index),
                            size: srun.font_size,
                            coords_key: meta.coords_key,
                            skew: if sf.synthesis.skew().is_some() { SYNTHETIC_OBLIQUE } else { 0 },
                            bold: srun.synth_bold,
                            baseline: meta.baseline,
                        };
                        let mut reqs: Vec<(u32, f32)> = Vec::new();
                        while gi < g_end_u && glyphs[gi].run_meta == rm_idx {
                            let g = glyphs[gi];
                            let x = if k == 1.0 { origin[0] + g.pen_x } else { origin[0] + g.pen_x * k };
                            reqs.push((inline.glyph_id(gi), x));
                            gi += 1;
                        }
                        self.prewarm_platform_glyphs(&face, k, &reqs);
                        if stamp.atlas_clock != self.atlas.clock {
                            invalidate_stale_pages(&mut stamp, masks, &self.atlas);
                        }
                        inks = active_inks(&self.raster, skia);
                    } else {
                        gi += 1;
                    }
                }
            }

            let mut cur_run = glyphs[g_start_u].run_meta;
            let first_meta = runs[cur_run as usize];
            let mut baseline = (origin[1] + first_meta.baseline * k).round();
            let mut plan = RunPlacePlan::new(
                baseline,
                shaped.runs[first_meta.run_index as usize].font_size * k,
                glide,
                quarters,
            );
            let mut cur_face: Option<Face> = None;
            let mut cur_atlas: Option<ResolvedAtlasRun> = None;
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
            let mut cur_platform = false;

            for gi in g_start_u..g_end_u {
                let g = glyphs[gi];
                if cur_run != g.run_meta {
                    let meta = runs[g.run_meta as usize];
                    let srun = &shaped.runs[meta.run_index as usize];
                    cur_run = g.run_meta;
                    baseline = (origin[1] + meta.baseline * k).round();
                    plan = RunPlacePlan::new(baseline, srun.font_size * k, glide, quarters);
                    cur_face = None;
                    cur_atlas = None;
                }
                let at = if k == 1.0 {
                    [origin[0] + g.pen_x, baseline + g.y]
                } else {
                    [origin[0] + g.pen_x * k, baseline + g.y * k]
                };
                let ink = if has_ink_spans {
                    self.ink_at(g.byte, &mut cursor)
                } else {
                    0
                };
                let out_byte = if bytes { g.byte } else { 0 };
                let pm = masks[gi].get();
                let state = pm.state();
                if state == MASK_COLOR {
                    let c = pm.unpack_color();
                    self.touch_color_glyph(c.index);
                    #[cfg(test)]
                    {
                        self.raster.color_replays += 1;
                    }
                    out.push(c.quad(at[0], at[1], glide, ink, out_byte));
                    inks = active_inks(&self.raster, skia);
                    continue;
                }
                let ([fx, fy], sub) = plan.place(at);
                let bucket = if ink == 0 {
                    bucket0
                } else {
                    inks.get(ink as usize).copied().unwrap_or(bucket0)
                };
                if let Some(bs_key) = PackedMask::bucket_sub_key(bucket, sub)
                    && pm.matches_bucket_sub(bs_key)
                {
                    if state == MASK_PLACED {
                        let mask = pm.unpack_atlas();
                        self.atlas.touch_mask(mask);
                        out.push(atlas_quad(mask, fx, fy, ink, out_byte));
                        continue;
                    }
                    if state == MASK_EMPTY {
                        continue;
                    }
                }
                let meta = runs[g.run_meta as usize];
                let face: &Face = cur_face.get_or_insert_with(|| {
                    let srun = &shaped.runs[meta.run_index as usize];
                    let sf = &shaped.faces[srun.face_id as usize];
                    let font = crate::fonts::blob::FontData::new(sf.blob.clone(), sf.index);
                    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
                    {
                        cur_platform = crate::fonts::WEB_PLATFORM_TEXT || crate::fonts::platform_face::is(&font);
                    }
                    Face {
                        font,
                        size: srun.font_size,
                        coords_key: meta.coords_key,
                        skew: if sf.synthesis.skew().is_some() { SYNTHETIC_OBLIQUE } else { 0 },
                        bold: srun.synth_bold,
                        baseline: meta.baseline,
                    }
                });
                let coords = shaped.run_coords(meta.run_index as usize);
                let gid = inline.glyph_id(gi);
                #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
                let placed = if cur_platform {
                    self.push_glyph(face, coords, gid, at, k, ink, out_byte, out)
                } else {
                    let run = cur_atlas.get_or_insert_with(|| self.raster.prepare_atlas_run(self.smoothing, face, k));
                    self.raster.push_glyph_atlas_run(&mut self.atlas, run, face, coords, gid, at, ([fx, fy], sub), ink, out_byte, out)
                };
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
                let placed = {
                    let run = cur_atlas.get_or_insert_with(|| self.raster.prepare_atlas_run(self.smoothing, face, k));
                    self.raster.push_glyph_atlas_run(&mut self.atlas, run, face, coords, gid, at, ([fx, fy], sub), ink, out_byte, out)
                };
                if stamp.atlas_clock != self.atlas.clock {
                    invalidate_stale_pages(&mut stamp, masks, &self.atlas);
                }
                match placed {
                    Placed::Atlas(mask, sub) => match PackedMask::pack_atlas(mask, sub, bucket) {
                        Some(packed) => {
                            masks[gi].set(packed);
                            let p = usize::from(mask.page);
                            if p < MAX_OVERFLOW_PAGES {
                                stamp.page_gens[p] = self.atlas.page_gen(u16::from(mask.page));
                                stamp.page_mask |= 1u8 << p;
                            }
                        }
                        None => masks[gi].set(PackedMask::UNKNOWN),
                    },
                    Placed::Empty(sub) => match PackedMask::pack_empty(sub, bucket) {
                        Some(packed) => masks[gi].set(packed),
                        None => masks[gi].set(PackedMask::UNKNOWN),
                    },
                    Placed::Color(c) => match PackedMask::pack_color(c) {
                        Some(packed) => masks[gi].set(packed),
                        None => masks[gi].set(PackedMask::UNKNOWN),
                    },
                    Placed::Other => masks[gi].set(PackedMask::UNKNOWN),
                }
                inks = active_inks(&self.raster, skia);
            }
        }
        inline.mask_stamp.set(stamp);
    }
}

/// Invalidates only cached inline masks on evicted atlas pages (preserving 100% of placements on
/// surviving pages, empty glyphs, and color glyphs), falling back to full monochrome invalidation
/// only when `Atlas::global_clock()` advances.
#[cold]
#[inline(never)]
fn invalidate_stale_pages(stamp: &mut MaskEpochStamp, masks: &[Cell<PackedMask>], atlas: &Atlas) {
    stamp.atlas_clock = atlas.clock;
    let global = atlas.global_clock();
    if stamp.global_clock != global {
        stamp.global_clock = global;
        stamp.page_gens = copy_page_gens(atlas);
        stamp.page_mask = 0;
        for slot in masks {
            if slot.get().state() != MASK_COLOR {
                slot.set(PackedMask::UNKNOWN);
            }
        }
        return;
    }
    let current = copy_page_gens(atlas);
    let mut evicted_mask = 0u8;
    for (p, &cur_gen) in current.iter().enumerate().take(MAX_OVERFLOW_PAGES) {
        let bit = 1u8 << p;
        if (stamp.page_mask & bit) != 0 && stamp.page_gens[p] != cur_gen {
            evicted_mask |= bit;
        }
    }
    stamp.page_gens = current;
    if evicted_mask == 0 {
        return;
    }
    for slot in masks {
        let pm = slot.get();
        if pm.state() == MASK_PLACED {
            let p = pm.page();
            if usize::from(p) < MAX_OVERFLOW_PAGES && (evicted_mask & (1u8 << p)) != 0 {
                slot.set(PackedMask::UNKNOWN);
            }
        }
    }
    stamp.page_mask &= !evicted_mask;
}
