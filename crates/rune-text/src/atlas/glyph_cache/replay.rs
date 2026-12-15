//! [`TextSystem`]'s cached emission: the first frame flattens the lines a layout shows into
//! its [`GlyphCache`](super::GlyphCache) entry, later frames replay them bit for bit.
use super::super::glyph_emit::{Placed, atlas_quad, first_line_in_band, place};
use super::{
    COLOR, EMPTY, Entry, Key, MAX_BUCKET, MAX_ENTRY_GLYPHS, PLACED, PackedMask, UNFLAT,
    color_as_mask, mask_as_color, pack_sub, push_spare, take_spare,
};
use crate::*;

/// Counts non-hidden glyphs across `lines`, returning `Some((band_glyphs, unflat_glyphs))`
/// when `band_glyphs <= limit`, or `None` as soon as non-hidden glyphs exceed `limit`.
/// Already-flattened lines in `existing` contribute their cached glyph count in O(1).
fn count_unflat_band_glyphs(
    layout: &Layout<Ink>,
    lines: std::ops::Range<usize>,
    existing: Option<&[(u32, u32)]>,
    limit: usize,
) -> Option<(usize, usize)> {
    let mut band_glyphs = 0usize;
    let mut unflat_glyphs = 0usize;
    for i in lines {
        if let Some(&(s, e)) = existing.and_then(|ex| ex.get(i))
            && s != UNFLAT
        {
            band_glyphs = band_glyphs.saturating_add((e - s) as usize);
            if band_glyphs > limit {
                return None;
            }
            continue;
        }
        let Some(line) = layout.get(i) else { continue };
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            if crate::is_hidden_size(gr.run().font_size()) {
                continue;
            }
            let glyphs = gr.glyphs();
            match glyphs.size_hint() {
                (lo, Some(hi)) if lo == hi => {
                    band_glyphs = band_glyphs.saturating_add(lo);
                    unflat_glyphs = unflat_glyphs.saturating_add(lo);
                    if band_glyphs > limit {
                        return None;
                    }
                }
                _ => {
                    for _ in glyphs {
                        band_glyphs += 1;
                        unflat_glyphs += 1;
                        if band_glyphs > limit {
                            return None;
                        }
                    }
                }
            }
        }
    }
    Some((band_glyphs, unflat_glyphs))
}

impl TextSystem {
    /// [`Self::glyphs_in_band`] for a layout a node paints frame after frame: the first frame
    /// flattens the lines it shows, later ones replay them. Same quads, same order.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_in_band_cached(
        &mut self,
        layout: &Rc<Layout<Ink>>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        band: std::ops::Range<f32>,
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
        layout: &Rc<Layout<Ink>>,
        line_range: std::ops::Range<usize>,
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
        let mut cache = std::mem::take(&mut self.glyph_cache);
        let skia = self.direct_write();
        let apple = self.glyph_key_tag(skia);
        let inks = if skia {
            self.windows.inks()
        } else {
            self.apple.inks()
        };
        let key = Key {
            layout: Rc::as_ptr(layout).addr(),
            inks: inks.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
                (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
            }),
            apple,
        };
        cache.last_inks = key.inks;
        cache.last_apple = key.apple;
        let frame = cache.frame;
        let k_bits = k.to_bits();
        let admission = if let Some(entry) = cache.entries.get_mut(&key) {
            let fits = entry.k == k_bits && entry.inks == inks;
            // A raster factor in motion changes every frame: draw directly until it rests.
            if !fits && entry.used + 1 >= frame {
                self.glyph_cache = cache;
                return self.glyphs_in_lines(layout, start..end, origin, k, bytes, out);
            }
            if fits
                && entry.glyphs.len() <= MAX_ENTRY_GLYPHS
                && entry.lines[start..end].iter().all(|&(s, _)| s != UNFLAT)
            {
                entry.used = frame;
                let mut cursor = 0usize;
                for i in start..end {
                    self.replay(entry, i, origin, k, bytes, &mut cursor, out);
                }
                self.glyph_cache = cache;
                return;
            }
            let needs_reset = !fits || entry.glyphs.len() > MAX_ENTRY_GLYPHS;
            let existing = (!needs_reset).then_some(entry.lines.as_slice());
            count_unflat_band_glyphs(layout, start..end, existing, MAX_ENTRY_GLYPHS)
                .map(|(band, unflat)| (needs_reset, band, unflat))
        } else {
            count_unflat_band_glyphs(layout, start..end, None, MAX_ENTRY_GLYPHS)
                .map(|(band, unflat)| (false, band, unflat))
        };
        let Some((needs_reset, band_glyphs, unflat_glyphs)) = admission else {
            if let Some(old) = cache.entries.remove(&key) {
                cache.bytes = cache.bytes.saturating_sub(old.size());
                push_spare(
                    &mut cache.spare_ring,
                    &mut cache.spare_ring_bytes,
                    old,
                    frame.saturating_add(1),
                );
                cache.sync_gauge();
            }
            self.glyph_cache = cache;
            return self.glyphs_in_lines(layout, start..end, origin, k, bytes, out);
        };
        let (entry, before) = match cache.entries.entry(key) {
            std::collections::hash_map::Entry::Occupied(o) => {
                let size = o.get().size();
                (o.into_mut(), size)
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                let mut e = take_spare(
                    &mut cache.spare,
                    &mut cache.spare_ring,
                    &mut cache.spare_ring_bytes,
                )
                .unwrap_or_default();
                e.layout = Rc::downgrade(layout);
                e.inks.clear();
                e.inks.extend_from_slice(inks);
                e.k = k_bits;
                e.atlas_clock = self.atlas.clock;
                e.global_clock = self.atlas.global_clock();
                e.page_gens = self.atlas.page_gens();
                e.color_epoch = self.color_epoch;
                e.used = frame;
                e.clear(layout.len());
                (v.insert(e), 0)
            }
        };
        let reset = needs_reset || entry.glyphs.len() + unflat_glyphs > MAX_ENTRY_GLYPHS;
        if reset {
            entry.k = k_bits;
            entry.inks.clear();
            entry.inks.extend_from_slice(inks);
            entry.atlas_clock = self.atlas.clock;
            entry.global_clock = self.atlas.global_clock();
            entry.page_gens = self.atlas.page_gens();
            entry.color_epoch = self.color_epoch;
            entry.clear(layout.len());
        }
        let target = if reset {
            band_glyphs
        } else {
            entry.glyphs.len() + unflat_glyphs
        };
        if target > MAX_ENTRY_GLYPHS / 2 && entry.glyphs.capacity() < target {
            entry.glyphs.reserve_exact(target - entry.glyphs.len());
        }
        entry.used = frame;
        let mut table = std::mem::take(&mut self.cluster_scratch);
        let mut coords = std::mem::take(&mut self.coords_scratch);
        let mut cursor = 0usize;
        let mut cleared_faces = false;
        let mut overflow_at = None;
        for i in start..end {
            if entry.lines[i].0 == UNFLAT {
                if !entry.flatten(layout, i, &mut table, &mut coords) {
                    if !cleared_faces && !entry.faces.is_empty() {
                        cleared_faces = true;
                        entry.clear(layout.len());
                        if !entry.flatten(layout, i, &mut table, &mut coords) {
                            overflow_at = Some(i);
                            break;
                        }
                    } else {
                        overflow_at = Some(i);
                        break;
                    }
                }
                cache.flattened += 1;
            }
            self.replay(entry, i, origin, k, bytes, &mut cursor, out);
        }
        self.cluster_scratch = table;
        self.coords_scratch = coords;
        cache.bytes = (cache.bytes + entry.size()).saturating_sub(before);
        cache.sync_gauge();
        self.glyph_cache = cache;
        if let Some(from) = overflow_at {
            self.glyphs_in_lines(layout, from..end, origin, k, bytes, out);
        }
    }

    /// Line `i`'s quads from `entry`, positioned as [`Self::glyphs_in_band`] positions them.
    #[allow(clippy::too_many_arguments)]
    fn replay(
        &mut self,
        entry: &mut Entry,
        i: usize,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        cursor: &mut usize,
        out: &mut Vec<GlyphQuad>,
    ) {
        if entry.color_epoch != self.color_epoch {
            // Colour glyphs compacted or cleared: re-resolve only colour glyph indices.
            entry.color_epoch = self.color_epoch;
            for g in &mut entry.glyphs {
                if g.state() == COLOR {
                    g.set_unknown();
                }
            }
        }
        let (start, end) = entry.lines[i];
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        if self.glyph_effect.is_none() && start < end {
            let mut gi = start as usize;
            let end_u = end as usize;
            while gi < end_u {
                let g_face = entry.glyphs[gi].face();
                let face_ref = &entry.faces[g_face as usize].0;
                if crate::fonts::platform_face::is(&face_ref.font) {
                    let mut reqs: Vec<(u32, f32)> = Vec::new();
                    while gi < end_u && entry.glyphs[gi].face() == g_face {
                        let g = entry.glyphs[gi];
                        let x = if k == 1.0 { origin[0] + g.rel + g.x } else { origin[0] + (g.rel + g.x) * k };
                        reqs.push((entry.glyph_id(gi), x));
                        gi += 1;
                    }
                    self.prewarm_platform_glyphs(face_ref, k, &reqs);
                } else {
                    gi += 1;
                }
            }
        }
        let (mut face, mut baseline, mut size) = (None, 0.0, 0.0);
        let quarters = self.quarter_pens();
        for gi in start as usize..end as usize {
            if entry.atlas_clock != self.atlas.clock {
                invalidate_stale_pages(entry, &self.atlas);
            }
            let g = entry.glyphs[gi];
            let g_face = g.face();
            let f = &entry.faces[g_face as usize];
            if face != Some(g_face) {
                (face, baseline, size) = (
                    Some(g_face),
                    (origin[1] + f.0.baseline * k).round(),
                    f.0.size * k,
                );
            }
            let at = if k == 1.0 {
                [origin[0] + g.rel + g.x, baseline + g.y]
            } else {
                [origin[0] + (g.rel + g.x) * k, baseline + g.y * k]
            };
            let ink = if self.ink_spans.is_empty() {
                0
            } else {
                self.ink_at(g.byte, cursor)
            };
            let out_byte = if bytes { g.byte } else { 0 };
            let state = g.state();
            if state == COLOR {
                let c = mask_as_color(g.mask);
                self.touch_color_glyph(c.index);
                #[cfg(test)]
                {
                    self.color_replays += 1;
                }
                out.push(c.quad(at[0], at[1], self.glide, ink, out_byte));
                continue;
            }
            let ([fx, fy], sub) = place(at, size, self.glide, quarters);
            let bucket = entry
                .inks
                .get(ink as usize)
                .or(entry.inks.first())
                .copied()
                .unwrap_or(0);
            if let Some(sub_p) = pack_sub(sub)
                && bucket <= MAX_BUCKET
                && g.sub_packed() == sub_p
                && g.bucket() == bucket
            {
                if state == PLACED {
                    let mask = g.mask.unpack_atlas();
                    self.atlas.touch_mask(mask);
                    out.push(atlas_quad(mask, fx, fy, ink, out_byte));
                    continue;
                }
                if state == EMPTY {
                    continue;
                }
            }
            let gid = entry.glyph_id(gi);
            let placed = self.push_glyph(
                &f.0,
                &entry.coords[f.1 as usize..f.2 as usize],
                gid,
                at,
                k,
                ink,
                out_byte,
                out,
            );
            if entry.atlas_clock != self.atlas.clock {
                invalidate_stale_pages(entry, &self.atlas);
            }
            match placed {
                Placed::Atlas(mask, sub) => match PackedMask::pack_atlas(mask, sub, bucket) {
                    Some(packed) => {
                        entry.glyphs[gi].set_state(PLACED, packed);
                        let p = usize::from(mask.page);
                        if p < MAX_OVERFLOW_PAGES {
                            entry.page_gens[p] = self.atlas.page_gen(u16::from(mask.page));
                            entry.page_mask |= 1u8 << p;
                        }
                    }
                    None => entry.glyphs[gi].set_unknown(),
                },
                Placed::Empty(sub) => match PackedMask::pack_empty(sub, bucket) {
                    Some(packed) => entry.glyphs[gi].set_state(EMPTY, packed),
                    None => entry.glyphs[gi].set_unknown(),
                },
                Placed::Color(c) => match color_as_mask(c) {
                    Some(packed) => entry.glyphs[gi].set_state(COLOR, packed),
                    None => entry.glyphs[gi].set_unknown(),
                },
                Placed::Other => entry.glyphs[gi].set_unknown(),
            }
        }
    }
}

/// Invalidates only cached glyphs on evicted pages (preserving 100% of placements on surviving
/// pages, blank glyphs, and colour glyphs), falling back to full monochrome invalidation only
/// when `Atlas::global_clock()` advances (outline mask resets, full mask purge, or direct clock bump).
#[cold]
#[inline(never)]
fn invalidate_stale_pages(entry: &mut Entry, atlas: &Atlas) {
    entry.atlas_clock = atlas.clock;
    let global = atlas.global_clock();
    if entry.global_clock != global {
        entry.global_clock = global;
        entry.page_gens = atlas.page_gens();
        entry.page_mask = 0;
        for g in &mut entry.glyphs {
            if g.state() != COLOR {
                g.set_unknown();
            }
        }
        return;
    }
    let current = atlas.page_gens();
    let mut evicted_mask = 0u8;
    for (p, &cur_gen) in current.iter().enumerate() {
        let bit = 1u8 << p;
        if (entry.page_mask & bit) != 0 && entry.page_gens[p] != cur_gen {
            evicted_mask |= bit;
        }
    }
    entry.page_gens = current;
    if evicted_mask == 0 {
        return;
    }
    for g in &mut entry.glyphs {
        if g.state() == PLACED {
            let p = g.mask.page();
            if usize::from(p) < MAX_OVERFLOW_PAGES && (evicted_mask & (1u8 << p)) != 0 {
                g.set_unknown();
            }
        }
    }
    entry.page_mask &= !evicted_mask;
}
