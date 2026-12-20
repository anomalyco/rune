//! Recover pixel coverage from filled atlas masks or retained outlines.

use rune_paint::{Instance, Kind, shader_consts};

use super::{Fill, OutlineEpochEvent, Residency};
use crate::atlas::MAX_OVERFLOW_PAGES;
use crate::{
    ATLAS_SIZE, Atlas, AtlasBacking, AtlasGlyph, FxHashMap, FxHashSet, GlyphKey, GlyphQuad,
};

impl Atlas {
    /// Finds the `(GlyphKey, AtlasGlyph)` for a settled `Residency::GpuMask` sampled by `quad`.
    #[doc(hidden)] pub fn gpu_mask_for_quad(&self, quad: &GlyphQuad) -> Option<(GlyphKey, AtlasGlyph)> {
        if quad.color != 0 || quad.outline.is_some() || !self.outline_fills {
            return None;
        }
        let page = quad.atlas_page();
        let [uxf, uyf] = quad.atlas_uv();
        if uxf < 0.0 || uyf < 0.0 {
            return None;
        }
        let (ux, uy) = (uxf as u32, uyf as u32);
        self.map.iter().find_map(|(&key, r)| match *r {
            Residency::GpuMask(g)
                if usize::from(g.page) == page && u32::from(g.x) == ux && u32::from(g.y) == uy =>
            {
                Some((key, g))
            }
            _ => None,
        })
    }

    #[doc(hidden)] pub fn outline_fill_for_quad(&self, quad: &GlyphQuad) -> Option<(Fill, [u32; 2], u32, u32, bool, u32, usize)> {
        if quad.color != 0 {
            return None;
        }
        let w = quad.rect[2].round() as u32;
        let h = quad.rect[3].round() as u32;
        if w == 0 || h == 0 {
            return None;
        }
        let need = (w as usize).checked_mul(h as usize)?;
        if let Some(o) = quad.outline {
            let lcd = o.coverage == 3;
            let fill = Fill {
                record: o.record,
                hint: o.hint,
                scale: o.scale,
                radius: o.radius,
                pen: [if lcd { (o.pen[0] - quad.rect[0]) * 3.0 } else { o.pen[0] - quad.rect[0] }, o.pen[1] - quad.rect[1]],
                coverage: o.coverage,
            };
            return Some((fill, [0, 0], if lcd { w * 3 } else { w }, h, lcd, w, need));
        }
        if !self.outline_fills {
            return None;
        }
        let page = quad.atlas_page();
        let [uxf, uyf] = quad.atlas_uv();
        if uxf < 0.0 || uyf < 0.0 {
            return None;
        }
        let (ux, uy) = (uxf as u32, uyf as u32);
        let (g, fill) = self.map.values().find_map(|r| match *r {
            Residency::Pending(g, fill) | Residency::Filled(g, fill)
                if usize::from(g.page) == page && u32::from(g.x) == ux && u32::from(g.y) == uy => Some((g, fill)),
            _ => None,
        })?;
        Some((fill, [u32::from(g.x), u32::from(g.y)], u32::from(g.w), u32::from(g.h), g.lcd, w, need))
    }

    /// Copies `quad`'s grayscale coverage mask (`w × h` bytes, `0..=255`, row-major) into `out`.
    ///
    /// Works for CPU-uploaded alpha and LCD masks (averaging 3-subpixel LCD masks to grayscale
    /// coverage per pixel) as well as GPU-filled Windfoil masks (`Residency::Pending` /
    /// `Residency::Filled`) and direct outline quads while their outline texels are retained on
    /// the CPU. Returns `None` for outline quads whose texels were dropped in
    /// [`crate::outline::OutlineBacking::Gpu`] (call [`crate::TextSystem::copy_glyph_mask`] to
    /// re-extract on demand).
    #[doc(hidden)]
    pub fn copy_glyph_mask(&self, quad: &GlyphQuad, out: &mut Vec<u8>) -> Option<(u32, u32)> {
        if quad.color != 0 {
            return None;
        }
        if let Some((fill, at, raw_w, h, lcd, w, need)) = self.outline_fill_for_quad(quad) {
            if !self.outlines.has_cpu_record(fill.record, fill.hint) {
                return None;
            }
            return self.fill_grayscale_mask(&fill, at, raw_w, h, lcd, w, need, out);
        }
        let w = quad.rect[2].round() as u32;
        let h = quad.rect[3].round() as u32;
        if w == 0 || h == 0 {
            return None;
        }
        let need = (w as usize).checked_mul(h as usize)?;
        let page = quad.atlas_page();
        let [uxf, uyf] = quad.atlas_uv();
        if uxf < 0.0 || uyf < 0.0 {
            return None;
        }
        let (ux, uy) = (uxf as u32, uyf as u32);
        let src_w = if quad.lcd { w.checked_mul(3)? } else { w };
        if ux.checked_add(src_w)? > ATLAS_SIZE {
            return None;
        }
        if let Some(data) = self.page_data(page).filter(|d| !d.is_empty()) {
            let stride = ATLAS_SIZE as usize;
            let end_row = (uy.checked_add(h)? as usize).checked_mul(stride)?;
            if end_row > data.len() {
                return None;
            }
            out.clear();
            out.reserve(need);
            for row in 0..h {
                let base = (uy + row) as usize * stride + ux as usize;
                if quad.lcd {
                    for x in 0..w as usize {
                        let p = base + x * 3;
                        out.push(((u16::from(data[p]) + u16::from(data[p + 1]) + u16::from(data[p + 2]) + 1) / 3) as u8);
                    }
                } else {
                    out.extend_from_slice(&data[base..base + w as usize]);
                }
            }
            return Some((w, h));
        }
        let raw = self.sparse(page)?.find_mask(ux, uy, src_w, h)?;
        out.clear();
        out.reserve(need);
        if quad.lcd {
            for px in raw.as_chunks::<3>().0 {
                out.push(((u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2]) + 1) / 3) as u8);
            }
        } else {
            out.extend_from_slice(raw);
        }
        Some((w, h))
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_grayscale_mask(
        &self,
        fill: &Fill,
        at: [u32; 2],
        raw_w: u32,
        h: u32,
        lcd: bool,
        w: u32,
        need: usize,
        out: &mut Vec<u8>,
    ) -> Option<(u32, u32)> {
        if lcd {
            let mut raw = Vec::with_capacity((raw_w as usize).checked_mul(h as usize)?);
            crate::outline::fill_mask(&self.outlines, fill, at, raw_w, h, &mut raw);
            if raw.len() != need.checked_mul(3)? {
                return None;
            }
            out.clear();
            out.reserve(need);
            for px in raw.as_chunks::<3>().0 {
                out.push(((u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2]) + 1) / 3) as u8);
            }
        } else {
            out.clear();
            out.reserve(need);
            crate::outline::fill_mask(&self.outlines, fill, at, raw_w, h, out);
            if out.len() != need {
                return None;
            }
        }
        Some((w, h))
    }

    /// Every mask the GPU filled whose CPU outline texels are still retained, by page, with the
    /// bytes `outline::fill_mask` gives for it (`Renderer::fill_drift` compares the two).
    ///
    /// Masks whose outline texels were dropped by `OutlineBacking::Gpu` or promoted to settled
    /// `Residency::GpuMask` are skipped rather than emitting blank zero masks.
    #[doc(hidden)]
    pub fn gpu_fills(&self) -> Vec<(u16, [u32; 4], Vec<u8>)> {
        self.gpu_fills_with_unavailable().0
    }

    /// Like [`Self::gpu_fills`], also returning the count of GPU-filled masks whose CPU reference
    /// is unavailable from `Atlas` alone (dropped `Residency::Filled` outline records plus settled
    /// `Residency::GpuMask` entries whose outline epoch was already released).
    #[doc(hidden)]
    pub fn gpu_fills_with_unavailable(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) {
        let mut fills = Vec::new();
        let mut unavailable = 0usize;
        for r in self.map.values() {
            match *r {
                Residency::Filled(g, fill) => {
                    let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let Some(need) = (w as usize).checked_mul(h as usize) else {
                        unavailable += 1;
                        continue;
                    };
                    if !self.outlines.has_cpu_record(fill.record, fill.hint) {
                        unavailable += 1;
                        continue;
                    }
                    let mut bytes = Vec::with_capacity(need);
                    crate::outline::fill_mask(&self.outlines, &fill, [x, y], w, h, &mut bytes);
                    if bytes.len() != need {
                        unavailable += 1;
                        continue;
                    }
                    fills.push((u16::from(g.page), [x, y, w, h], bytes));
                }
                Residency::GpuMask(g) => {
                    if g.w > 0 && g.h > 0 {
                        unavailable += 1;
                    }
                }
                Residency::Blank | Residency::Uploaded(_) | Residency::Pending(..) => {}
            }
        }
        (fills, unavailable)
    }
}

impl crate::raster::RasterState {
    #[doc(hidden)] pub fn gpu_fills_reconstructed(
        &self,
        atlas: &Atlas,
        fonts: &crate::fonts::collection::FontCollection,
    ) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) {
        let mut fills = Vec::new();
        let mut unavailable = 0usize;
        for (key, r) in &atlas.map {
            match *r {
                Residency::Filled(g, fill) => {
                    let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let Some(need) = (w as usize).checked_mul(h as usize) else {
                        unavailable += 1;
                        continue;
                    };
                    let mut bytes = Vec::with_capacity(need);
                    if atlas.outlines.has_cpu_record(fill.record, fill.hint) {
                        crate::outline::fill_mask(&atlas.outlines, &fill, [x, y], w, h, &mut bytes);
                    } else if let Some((local_store, local_fill)) = self.rebuild_outline_fill(atlas, fonts, &fill) {
                        crate::outline::fill_mask(&local_store, &local_fill, [x, y], w, h, &mut bytes);
                    } else {
                        unavailable += 1;
                        continue;
                    }
                    if bytes.len() != need {
                        unavailable += 1;
                        continue;
                    }
                    fills.push((u16::from(g.page), [x, y, w, h], bytes));
                }
                Residency::GpuMask(g) => {
                    let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let Some(need) = (w as usize).checked_mul(h as usize) else {
                        unavailable += 1;
                        continue;
                    };
                    match self.reconstruct_gpu_mask_at(atlas, fonts, key, g, [x, y]) {
                        Some(bytes) if bytes.len() == need => {
                            fills.push((u16::from(g.page), [x, y, w, h], bytes));
                        }
                        _ => unavailable += 1,
                    }
                }
                Residency::Blank | Residency::Uploaded(_) | Residency::Pending(..) => {}
            }
        }
        (fills, unavailable)
    }
}

struct MaterializedSlot {
    key: GlyphKey,
    page: usize,
    rect: [u32; 4],
    glyph: AtlasGlyph,
    bytes: Vec<u8>,
    was_pending: bool,
}

fn commit_bitmap_slots(atlas: &mut Atlas, to_write: Vec<MaterializedSlot>) {
    if to_write.is_empty() {
        return;
    }
    let mut pending_removed: Option<FxHashSet<GlyphKey>> = None;
    for slot in to_write {
        atlas.write_cpu_fill(slot.page, slot.rect, &slot.bytes);
        if let Some(entry) = atlas.map.get_mut(&slot.key) {
            *entry = Residency::Uploaded(slot.glyph);
        }
        atlas.dec_gpu_only(slot.page);
        if slot.was_pending {
            pending_removed
                .get_or_insert_with(FxHashSet::default)
                .insert(slot.key);
        }
    }
    if let Some(removed) = pending_removed {
        for queue in &mut atlas.fills {
            if !queue.is_empty() {
                queue.retain(|k| !removed.contains(k));
            }
        }
        if !atlas.has_pending_fills() {
            atlas.fills.clear();
            atlas.step_outline_epoch(OutlineEpochEvent::FillsDrained {
                has_records: atlas.outlines.has_records(),
            });
        }
    }
}

impl crate::raster::RasterState {
    /// Materializes CPU-readable glyph masks solely for the `Kind::Glyph` entries referenced by
    /// `instances` (such as a Win32 layered tooltip slice), leaving unrelated GPU-only entries
    /// untouched and never calling `Atlas::put` or `Atlas::reset` on the shared atlas.
    ///
    /// When any direct-outline quad references a `(record, hint)` pair whose CPU texels were
    /// dropped in [`crate::outline::OutlineBacking::Gpu`], every direct-outline record referenced
    /// by `instances` is populated into the caller-owned `scratch_outlines` store and its
    /// `(record, hint)` indices are rewritten in place inside `instances` without mutating
    /// `atlas.outlines`.
    ///
    /// Returns `true` only when every referenced bitmap and direct-outline glyph is CPU-readable.
    /// Returns `false` (leaving `atlas`, `instances`, and `scratch_outlines` clean/unmodified) if
    /// any reconstruction fails, a glyph slot is missing, `OUTLINE_MODE_SLUG` is encountered, or
    /// `scratch_outlines` reaches its row limit.
    #[doc(hidden)]
    #[must_use]
    pub fn materialize_cpu_glyphs(
        &self,
        atlas: &mut Atlas,
        fonts: &crate::fonts::collection::FontCollection,
        instances: &mut [Instance],
        scratch_outlines: &mut crate::outline::OutlineStore,
    ) -> bool {
        if scratch_outlines.has_records() {
            scratch_outlines.clear_records();
        }
        let mut missing_slots: Option<FxHashSet<(usize, u16, u16)>> = None;
        let mut outline_quads: Vec<(usize, u32, u32)> = Vec::new();
        let mut has_dropped_outline = false;
        let page_count = atlas.page_count();
        let gpu_backing = atlas.backing() == AtlasBacking::Gpu;
        let check_bitmap = atlas.outline_fills;

        for (idx, inst) in instances.iter().enumerate() {
            if inst.kind() != Some(Kind::Glyph) {
                continue;
            }
            if inst.radii[3] > 0.0 {
                let mode_f = inst.border[3];
                if !mode_f.is_finite()
                    || mode_f < 0.0
                    || mode_f == shader_consts::OUTLINE_MODE_SLUG as f32
                    || (mode_f + 0.5) as u32 == shader_consts::OUTLINE_MODE_SLUG
                {
                    return false;
                }
                if !inst.rect.iter().all(|v| v.is_finite())
                    || inst.rect[2] <= 0.0
                    || inst.rect[3] <= 0.0
                {
                    continue;
                }
                if !inst.radii[3].is_finite()
                    || !inst.border[0].is_finite()
                    || !inst.border[1].is_finite()
                    || !inst.border[2].is_finite()
                    || inst.border[0] <= 0.0
                    || inst.border[1] < 0.0
                {
                    return false;
                }
                let rec = inst.border[0] as u32;
                let hint = inst.border[1] as u32;
                if rec == 0 {
                    return false;
                }
                if !atlas.outlines.has_cpu_record(rec, hint) {
                    has_dropped_outline = true;
                }
                outline_quads.push((idx, rec, hint));
                continue;
            }
            if !inst.rect.iter().all(|v| v.is_finite())
                || inst.rect[2] <= 0.0
                || inst.rect[3] <= 0.0
            {
                continue;
            }
            let page_f = inst.params[2];
            if !page_f.is_finite() || page_f < 0.0 {
                return false;
            }
            let page = page_f as usize;
            if page >= page_count {
                return false;
            }
            let (uxf, uyf) = (inst.uv[0], inst.uv[1]);
            if !uxf.is_finite() || !uyf.is_finite() || uxf < 0.0 || uyf < 0.0 {
                return false;
            }
            let (ux_u32, uy_u32) = (uxf as u32, uyf as u32);
            if ux_u32 >= ATLAS_SIZE || uy_u32 >= ATLAS_SIZE {
                return false;
            }
            let (ux, uy) = (ux_u32 as u16, uy_u32 as u16);
            let page_data_len = atlas.page_data(page).map_or(0, <[u8]>::len);
            let page_has_gpu_only =
                check_bitmap && !(page < MAX_OVERFLOW_PAGES && atlas.gpu_only_counts[page] == 0);
            if page_data_len == 0 {
                let allow_apron = inst.uv[2] > 0.0 || inst.params[0] != 0.0;
                if gpu_backing
                    && atlas.sparse(page).is_some_and(|s| s.contains_mask(ux, uy, allow_apron))
                {
                    continue;
                }
                if !page_has_gpu_only {
                    return false;
                }
                missing_slots
                    .get_or_insert_with(FxHashSet::default)
                    .insert((page, ux, uy));
            } else if page_has_gpu_only {
                missing_slots
                    .get_or_insert_with(FxHashSet::default)
                    .insert((page, ux, uy));
            } else {
                let need_end = (usize::from(uy) + 1) * ATLAS_SIZE as usize;
                if page_data_len < need_end {
                    return false;
                }
            }
        }

        let to_write = if let Some(mut missing) = missing_slots {
            let Some(slots) = self.collect_bitmap_slots(atlas, fonts, &mut missing) else {
                return false;
            };
            slots
        } else {
            Vec::new()
        };

        let outline_rewrites = if has_dropped_outline {
            let Some(rewrites) =
                self.populate_scratch_outlines(atlas, fonts, &outline_quads, scratch_outlines)
            else {
                return false;
            };
            rewrites
        } else {
            Vec::new()
        };

        commit_bitmap_slots(atlas, to_write);
        for (idx, new_rec, new_hint) in outline_rewrites {
            instances[idx].border[0] = new_rec as f32;
            instances[idx].border[1] = new_hint as f32;
        }
        true
    }

    fn collect_bitmap_slots(
        &self,
        atlas: &Atlas,
        fonts: &crate::fonts::collection::FontCollection,
        missing: &mut FxHashSet<(usize, u16, u16)>,
    ) -> Option<Vec<MaterializedSlot>> {
        let mut to_write = Vec::with_capacity(missing.len());
        for (&key, r) in &atlas.map {
            let (g, fill_opt, was_pending) = match *r {
                Residency::Pending(g, fill) => (g, Some(fill), true),
                Residency::Filled(g, fill) => (g, Some(fill), false),
                Residency::GpuMask(g) => (g, None, false),
                Residency::Blank | Residency::Uploaded(_) => continue,
            };
            let page = usize::from(g.page);
            if !missing.remove(&(page, g.x, g.y)) {
                continue;
            }
            let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
            if x == 0 || y == 0 || w == 0 || h == 0 {
                return None;
            }
            let need = (w as usize).checked_mul(h as usize)?;
            let bytes = if let Some(fill) = fill_opt {
                let mut buf = Vec::with_capacity(need);
                if atlas.outlines.has_cpu_record(fill.record, fill.hint) {
                    crate::outline::fill_mask(&atlas.outlines, &fill, [x, y], w, h, &mut buf);
                } else {
                    let (local_store, local_fill) = self.rebuild_outline_fill(atlas, fonts, &fill)?;
                    crate::outline::fill_mask(&local_store, &local_fill, [x, y], w, h, &mut buf);
                }
                buf
            } else {
                self.reconstruct_gpu_mask_at(atlas, fonts, &key, g, [x, y])?
            };
            if bytes.len() != need {
                return None;
            }
            to_write.push(MaterializedSlot {
                key,
                page,
                rect: [x, y, w, h],
                glyph: g,
                bytes,
                was_pending,
            });
            if missing.is_empty() {
                break;
            }
        }
        // Any remaining slot was not GPU-only in `atlas.map`; it is readable only when backed by a
        // live flat CPU `page_data` buffer covering its row (an `Uploaded` glyph or icon).
        for &(page, _ux, uy) in missing.iter() {
            let need_end = (usize::from(uy) + 1) * ATLAS_SIZE as usize;
            if atlas.page_data(page).is_none_or(|d| d.len() < need_end) {
                return None;
            }
        }
        Some(to_write)
    }

    fn populate_scratch_outlines(
        &self,
        atlas: &Atlas,
        fonts: &crate::fonts::collection::FontCollection,
        quads: &[(usize, u32, u32)],
        scratch: &mut crate::outline::OutlineStore,
    ) -> Option<Vec<(usize, u32, u32)>> {
        let result = (|| {
            let mut wanted_records = FxHashSet::default();
            let mut wanted_hints = FxHashSet::default();
            for &(_, rec, hint) in quads {
                wanted_records.insert(rec);
                if hint != 0 {
                    wanted_hints.insert(hint);
                }
            }
            let keys = atlas.outlines.collect_keys_for_records(&wanted_records);
            if keys.len() != wanted_records.len() {
                return None;
            }
            let mut rec_map =
                FxHashMap::with_capacity_and_hasher(wanted_records.len(), Default::default());
            for rec in wanted_records {
                let key = keys.get(&rec).copied()?;
                let blob = self.mask_font_blob(fonts, key.font)?;
                let font_ref = rune_font::FontRef::from_index(blob.as_ref(), key.index).ok()?;
                let coords: &[i16] = self
                    .outline_coords
                    .get(&(key.font, key.index, key.coords))
                    .map_or(&[], |c| c.as_ref());
                let hinting = crate::outline::Hinting::from_key(key.hinted);
                let new_rec = match crate::outline::extract_into_store(
                    scratch,
                    key,
                    &font_ref,
                    key.font,
                    key.index,
                    coords,
                    key.glyph as u16,
                    key.skew,
                    hinting,
                    || (),
                ) {
                    crate::outline::Found::Outline(g) => g.record,
                    crate::outline::Found::Empty | crate::outline::Found::Full => return None,
                };
                rec_map.insert(rec, new_rec);
            }
            let mut hint_map =
                FxHashMap::with_capacity_and_hasher(wanted_hints.len(), Default::default());
            for hint in wanted_hints {
                let bits = atlas.outlines.hint_bits_for_record(hint)?;
                let new_hint = scratch.push_hint_bits(bits);
                if new_hint == 0 {
                    return None;
                }
                hint_map.insert(hint, new_hint);
            }
            let mut rewrites = Vec::with_capacity(quads.len());
            for &(idx, rec, hint) in quads {
                let new_rec = rec_map.get(&rec).copied()?;
                let new_hint = if hint == 0 { 0 } else { hint_map.get(&hint).copied()? };
                rewrites.push((idx, new_rec, new_hint));
            }
            Some(rewrites)
        })();
        if result.is_none() {
            scratch.clear_records();
        }
        result
    }
}
