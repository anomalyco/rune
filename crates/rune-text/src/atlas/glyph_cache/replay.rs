//! [`TextSystem`]'s cached emission: the first frame flattens the lines a layout shows into
//! its [`GlyphCache`](super::GlyphCache) entry, later frames replay them bit for bit.
use super::super::glyph_emit::{Placed, atlas_quad, first_line_in_band, place};
use super::{
    COLOR, EMPTY, ENTRY_BYTES, Entry, Glyph, Key, MAX_BUCKET, PLACED, PackedMask, UNFLAT,
    color_as_mask, mask_as_color, pack_sub,
};
use crate::*;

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
        let frame = cache.frame;
        let (entry, before) = match cache.entries.entry(key) {
            std::collections::hash_map::Entry::Occupied(o) => {
                let size = o.get().size();
                (o.into_mut(), size)
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                let mut e = cache.spare.take().unwrap_or_default();
                e.layout = Rc::downgrade(layout);
                e.inks.clear();
                e.inks.extend_from_slice(inks);
                (e.k, e.clock, e.color_epoch, e.used) =
                    (k.to_bits(), self.atlas.clock, self.color_epoch, frame);
                e.clear(layout.len());
                (v.insert(e), 0)
            }
        };
        let fits = entry.k == k.to_bits() && entry.inks == inks;
        // A raster factor in motion changes every frame: draw directly until it rests.
        if !fits && entry.used + 1 >= frame {
            self.glyph_cache = cache;
            return self.glyphs_in_lines(layout, start..end, origin, k, bytes, out);
        }
        if !fits || entry.glyphs.len() * size_of::<Glyph>() > ENTRY_BYTES {
            (entry.k, entry.inks, entry.clock, entry.color_epoch) = (
                k.to_bits(),
                inks.to_vec(),
                self.atlas.clock,
                self.color_epoch,
            );
            entry.clear(layout.len());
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
        let (mut face, mut baseline, mut size) = (None, 0.0, 0.0);
        let quarters = self.quarter_pens();
        for gi in start as usize..end as usize {
            if entry.clock != self.atlas.clock {
                // A page went: every alpha-atlas mask is looked up again; colour glyphs live outside it.
                entry.clock = self.atlas.clock;
                for g in &mut entry.glyphs {
                    if g.state() != COLOR {
                        g.set_unknown();
                    }
                }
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
            let g = &mut entry.glyphs[gi];
            match placed {
                Placed::Atlas(mask, sub) => match PackedMask::pack_atlas(mask, sub, bucket) {
                    Some(packed) => g.set_state(PLACED, packed),
                    None => g.set_unknown(),
                },
                Placed::Empty(sub) => match PackedMask::pack_empty(sub, bucket) {
                    Some(packed) => g.set_state(EMPTY, packed),
                    None => g.set_unknown(),
                },
                Placed::Color(c) => match color_as_mask(c) {
                    Some(packed) => g.set_state(COLOR, packed),
                    None => g.set_unknown(),
                },
                Placed::Other => g.set_unknown(),
            }
        }
    }
}
