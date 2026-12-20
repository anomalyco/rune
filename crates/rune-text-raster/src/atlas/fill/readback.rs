//! Recover pixel coverage from filled atlas masks or retained outlines.

use rune_paint::{Instance, Kind, shader_consts};

use super::{Fill, OutlineEpochEvent, Residency};
use crate::atlas::MAX_OVERFLOW_PAGES;
use crate::{ATLAS_SIZE, Atlas, AtlasBacking, AtlasGlyph, FxHashSet, GlyphKey, GlyphQuad};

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

#[derive(Clone, Copy)]
struct OutlineJob {
    idx: usize,
    rec: u32,
    hint: u32,
    scale: f32,
    z: f32,
    radius: f32,
    across: f32,
    pen_x: f32,
    pen_y: f32,
    x0: f32,
    y0: f32,
    w: u32,
    h: u32,
    exponent: f32,
}

impl OutlineJob {
    #[inline]
    fn mask_key(&self) -> [u32; 11] {
        [
            self.rec,
            self.hint,
            self.scale.to_bits(),
            self.z.to_bits(),
            self.radius.to_bits(),
            self.across.to_bits(),
            (self.pen_x - self.x0).to_bits(),
            (self.pen_y - self.y0).to_bits(),
            self.w,
            self.h,
            self.exponent.to_bits(),
        ]
    }
}

fn missing_outline_job(atlas: &Atlas, idx: usize, inst: &Instance) -> Option<OutlineJob> {
    let z = inst.radii[3];
    if !z.is_finite() || z <= 0.0 || inst.params[0] != 0.0 {
        return None;
    }
    if !inst.border.iter().all(|v| v.is_finite())
        || inst.border[0] < 0.0
        || inst.border[1] < 0.0
        || inst.border[3] < 0.0
    {
        return None;
    }
    let rec = inst.border[0] as u32;
    let hint = inst.border[1] as u32;
    let radius = inst.border[2];
    let mode = (inst.border[3] + 0.5) as u32;
    if mode == shader_consts::OUTLINE_MODE_SLUG || atlas.outlines.has_cpu_record(rec, hint) {
        return None;
    }
    let (pen_x, pen_y, scale) = (inst.radii[0], inst.radii[1], inst.radii[2]);
    if !pen_x.is_finite() || !pen_y.is_finite() || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    if !inst.rect.iter().all(|v| v.is_finite()) || inst.rect[2] <= 0.0 || inst.rect[3] <= 0.0 {
        return None;
    }
    let x0 = (inst.rect[0] - 0.5).ceil();
    let y0 = (inst.rect[1] - 0.5).ceil();
    let x1 = (inst.rect[0] + inst.rect[2] - 0.5).ceil();
    let y1 = (inst.rect[1] + inst.rect[3] - 0.5).ceil();
    if x1 <= x0 || y1 <= y0 || x0.abs() >= 8_388_608.0 || y0.abs() >= 8_388_608.0 {
        return None;
    }
    let (wf, hf) = (x1 - x0, y1 - y0);
    let max_side = (ATLAS_SIZE - 2) as f32;
    if wf > max_side || hf > max_side {
        return None;
    }
    let across = if mode == shader_consts::OUTLINE_MODE_SUBPIXEL_MASK {
        shader_consts::OUTLINE_SUBPIXEL_STRIDE
    } else {
        1.0
    };
    Some(OutlineJob {
        idx,
        rec,
        hint,
        scale,
        z,
        radius,
        across,
        pen_x,
        pen_y,
        x0,
        y0,
        w: wf as u32,
        h: hf as u32,
        exponent: inst.params[3],
    })
}

impl crate::raster::RasterState {
    /// Materializes CPU-readable glyph masks solely for the `Kind::Glyph` entries referenced by
    /// `instances` (such as a Win32 layered tooltip slice), leaving unrelated GPU-only entries
    /// untouched and never calling `Atlas::reset`.
    #[doc(hidden)]
    pub fn materialize_cpu_glyphs(
        &self,
        atlas: &mut Atlas,
        fonts: &crate::fonts::collection::FontCollection,
        instances: &mut [Instance],
    ) {
        let mut missing_slots: Option<FxHashSet<(usize, u16, u16)>> = None;
        let mut missing_outlines: Vec<OutlineJob> = Vec::new();
        let mut referenced_pages = 0u32;
        let page_count = atlas.page_count();
        let gpu_backing = atlas.backing() == AtlasBacking::Gpu;
        let check_bitmap = atlas.outline_fills;

        for (idx, inst) in instances.iter().enumerate() {
            if inst.kind() != Some(Kind::Glyph) {
                continue;
            }
            if inst.radii[3] > 0.0 {
                if let Some(job) = missing_outline_job(atlas, idx, inst) {
                    missing_outlines.push(job);
                }
                continue;
            }
            let page_f = inst.params[2];
            if !page_f.is_finite() || page_f < 0.0 {
                continue;
            }
            let page = page_f as usize;
            if page >= page_count {
                continue;
            }
            if page < 32 {
                referenced_pages |= 1u32 << page;
            }
            if !check_bitmap || (page < MAX_OVERFLOW_PAGES && atlas.gpu_only_counts[page] == 0) {
                continue;
            }
            let (uxf, uyf) = (inst.uv[0], inst.uv[1]);
            if !uxf.is_finite() || !uyf.is_finite() || uxf < 0.0 || uyf < 0.0 {
                continue;
            }
            let (ux_u32, uy_u32) = (uxf as u32, uyf as u32);
            if ux_u32 >= ATLAS_SIZE || uy_u32 >= ATLAS_SIZE {
                continue;
            }
            let (ux, uy) = (ux_u32 as u16, uy_u32 as u16);
            if gpu_backing
                && atlas.page_data(page).is_none_or(<[u8]>::is_empty)
                && atlas.sparse(page).is_some_and(|s| s.index.contains_key(&(ux, uy)))
            {
                continue;
            }
            missing_slots
                .get_or_insert_with(FxHashSet::default)
                .insert((page, ux, uy));
        }

        if let Some(missing) = missing_slots {
            self.materialize_bitmap_slots(atlas, fonts, &missing);
        }
        if !missing_outlines.is_empty() {
            for p in 0..page_count.min(32) {
                if (referenced_pages & (1u32 << p)) != 0 {
                    atlas.touch(p as u16, 0);
                }
            }
            self.materialize_outline_quads(atlas, fonts, instances, &mut missing_outlines);
        }
    }

    fn materialize_bitmap_slots(
        &self,
        atlas: &mut Atlas,
        fonts: &crate::fonts::collection::FontCollection,
        missing: &FxHashSet<(usize, u16, u16)>,
    ) {
        let mut to_write = Vec::with_capacity(missing.len());
        let mut remaining = missing.len();
        for (&key, r) in &atlas.map {
            let (g, fill_opt, was_pending) = match *r {
                Residency::Pending(g, fill) => (g, Some(fill), true),
                Residency::Filled(g, fill) => (g, Some(fill), false),
                Residency::GpuMask(g) => (g, None, false),
                Residency::Blank | Residency::Uploaded(_) => continue,
            };
            let page = usize::from(g.page);
            if !missing.contains(&(page, g.x, g.y)) {
                continue;
            }
            let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
            if x == 0 || y == 0 || w == 0 || h == 0 {
                continue;
            }
            let Some(need) = (w as usize).checked_mul(h as usize) else {
                continue;
            };
            let bytes = if let Some(fill) = fill_opt {
                let mut buf = Vec::with_capacity(need);
                if atlas.outlines.has_cpu_record(fill.record, fill.hint) {
                    crate::outline::fill_mask(&atlas.outlines, &fill, [x, y], w, h, &mut buf);
                } else if let Some((local_store, local_fill)) =
                    self.rebuild_outline_fill(atlas, fonts, &fill)
                {
                    crate::outline::fill_mask(&local_store, &local_fill, [x, y], w, h, &mut buf);
                } else {
                    continue;
                }
                buf
            } else {
                let Some(buf) = self.reconstruct_gpu_mask_at(atlas, fonts, &key, g, [x, y]) else {
                    continue;
                };
                buf
            };
            if bytes.len() != need {
                continue;
            }
            to_write.push(MaterializedSlot {
                key,
                page,
                rect: [x, y, w, h],
                glyph: g,
                bytes,
                was_pending,
            });
            remaining -= 1;
            if remaining == 0 {
                break;
            }
        }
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

    fn materialize_outline_quads(
        &self,
        atlas: &mut Atlas,
        fonts: &crate::fonts::collection::FontCollection,
        instances: &mut [Instance],
        jobs: &mut [OutlineJob],
    ) {
        jobs.sort_unstable_by_key(OutlineJob::mask_key);
        let mut bytes = Vec::new();
        let mut i = 0;
        while i < jobs.len() {
            let (rec, hint) = (jobs[i].rec, jobs[i].hint);
            let mut end = i + 1;
            while end < jobs.len() && jobs[end].rec == rec && jobs[end].hint == hint {
                end += 1;
            }
            let probe = Fill {
                record: rec,
                hint,
                scale: jobs[i].scale,
                radius: jobs[i].radius,
                pen: [0.0, 0.0],
                coverage: 0,
            };
            let Some((local_store, local_fill)) = self.rebuild_outline_fill(atlas, fonts, &probe)
            else {
                i = end;
                continue;
            };
            let mut last: Option<([u32; 11], AtlasGlyph)> = None;
            for job in &jobs[i..end] {
                let key = job.mask_key();
                let bake_gamma =
                    job.exponent.is_finite() && job.exponent > 0.0 && job.exponent != 1.0;
                let placed = if let Some((prev_key, prev_g)) = last
                    && prev_key == key
                {
                    prev_g
                } else {
                    let Some(need) = (job.w as usize).checked_mul(job.h as usize) else {
                        continue;
                    };
                    bytes.clear();
                    bytes.reserve(need);
                    let hw = 0.5 / job.z;
                    for row in 0..job.h {
                        let py = job.y0 + row as f32 + 0.5;
                        let ly = (job.pen_y - py) / job.z;
                        for col in 0..job.w {
                            let px = job.x0 + col as f32 + 0.5;
                            let lx = (px - job.pen_x) / job.across / job.z;
                            let cov = crate::outline::coverage(
                                &local_store,
                                local_fill.record,
                                local_fill.hint,
                                [lx, ly],
                                job.scale,
                                job.radius,
                                hw,
                            )
                            .clamp(0.0, 1.0);
                            let toned = if bake_gamma { cov.powf(job.exponent) } else { cov };
                            bytes.push((toned * 255.0).round_ties_even() as u8);
                        }
                    }
                    let Some(g) = atlas.put(job.w, job.h, &bytes, 0, 0) else {
                        continue;
                    };
                    last = Some((key, g));
                    g
                };
                let inst = &mut instances[job.idx];
                inst.rect = [job.x0, job.y0, job.w as f32, job.h as f32];
                inst.radii = [0.0; 4];
                inst.border = [0.0; 4];
                inst.params[0] = 0.0;
                inst.params[2] = f32::from(placed.page);
                if bake_gamma {
                    inst.params[3] = 1.0;
                }
                inst.uv = [f32::from(placed.x), f32::from(placed.y), 0.0, 0.0];
            }
            i = end;
        }
    }
}
