//! Read masks into the live atlas and capture its contents for the next cache write.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    Item, Mask, OFFERED, OutlineRebuild, SINK, Saving, SavingEffect, SavingEvent, Snapshot,
    StableKey, build_stamp, font_identity, is_poisoned_zero_mask,
};
use crate::atlas::fill::{QueuedFill, Residency};
use crate::atlas::place::{DIRECT_WRITE_KEY, Face, WINDFOIL_KEY};
use crate::atlas::Atlas;
use crate::fonts::collection::FontCollection;
use crate::raster::RasterState;
use crate::{FxHashMap, FxHashSet, GlyphKey, Icon, IconKey, Rasterized, outline};

impl RasterState {
    /// The cached mask for `key` (a Windfoil mask's), placed in the atlas as one the CPU drew;
    /// None when there's no cache or it lacks the mask.
    #[doc(hidden)] pub fn cached_mask(&mut self, atlas: &mut Atlas, key: &GlyphKey, face: &Face) -> Option<Rasterized> {
        let cache = self.masks.offered.clone()?;
        if cache.is_empty() { return None; }
        let font = self.font_hash(face);
        let entry = *cache.entries.get(&StableKey::of(key, font))?;
        if entry.w == 0 || entry.h == 0 {
            if rune_core::marks::counting() { rune_core::marks::add("text.mask_cache_hits", 1); }
            atlas.map.insert(*key, Residency::Blank);
            return Some(Rasterized::Empty);
        }
        let bytes = &cache.data[entry.range()];
        if is_poisoned_zero_mask(u32::from(entry.w), u32::from(entry.h), bytes) {
            return None;
        }
        if rune_core::marks::counting() { rune_core::marks::add("text.mask_cache_hits", 1); }
        let mut mask = atlas.put(u32::from(entry.w), u32::from(entry.h), bytes, i32::from(entry.left), i32::from(entry.top))?;
        mask.lcd = entry.lcd();
        atlas.map.insert(*key, Residency::Uploaded(mask));
        Some(Rasterized::Placed(mask))
    }

    /// The mask an earlier launch saved for `icon` on a `px` canvas (`key` is the atlas's),
    /// placed as a fresh drawing is; None when there's no cache or it lacks the icon. Either way
    /// the icon is noted, so a write can name it.
    #[doc(hidden)] pub fn cached_icon(&mut self, atlas: &mut Atlas, icon: &Icon, px: u32, key: IconKey) -> Option<Rasterized> {
        let stable = StableKey::icon(icon, key.size, key.stroke_scale);
        self.masks.icons.insert(key, stable);
        let cache = self.masks.offered.clone()?;
        let entry = *cache.entries.get(&stable)?;
        if entry.w == 0 || entry.h == 0 {
            if rune_core::marks::counting() { rune_core::marks::add("text.mask_cache_hits", 1); }
            return Some(Rasterized::Empty);
        }
        if u32::from(entry.w) != px || u32::from(entry.h) != px || entry.color() { return None; }
        let bytes = &cache.data[entry.range()];
        if is_poisoned_zero_mask(px, px, bytes) { return None; }
        let (slot, _) = atlas.put_bordered(px, bytes)?;
        if rune_core::marks::counting() { rune_core::marks::add("text.mask_cache_hits", 1); }
        Some(Rasterized::Placed(slot))
    }

    /// The colour glyph an earlier launch saved for `key` (its `color_key`), as a fresh paint
    /// gives it: the image and its placement. None when there's no cache or it lacks the glyph.
    #[doc(hidden)] pub fn cached_color(&mut self, key: &GlyphKey, face: &Face) -> Option<(rune_image::pixels::Pixels, rune_svg::Placement)> {
        let cache = self.masks.offered.clone()?;
        if !cache.color { return None; }
        let font = self.font_hash(face);
        let entry = *cache.entries.get(&StableKey::color(key, font))?;
        let (w, h) = (u32::from(entry.w), u32::from(entry.h));
        let bytes = &cache.data[entry.range()];
        if is_poisoned_zero_mask(w, h, bytes) { return None; }
        if rune_core::marks::counting() { rune_core::marks::add("text.mask_cache_hits", 1); }
        let pixels = rune_image::pixels::Pixels::new();
        pixels.set(w, h, bytes.to_vec());
        Some((pixels, rune_svg::Placement { left: i32::from(entry.left), top: i32::from(entry.top), width: w, height: h }))
    }

    /// Notes the font identity hash of a Windfoil mask or colour glyph without retaining a duplicate `FontBlob`.
    #[doc(hidden)] pub fn note_mask_font(&mut self, face: &Face) {
        self.masks
            .font_hashes
            .entry(face.font.data.id())
            .or_insert_with(|| font_identity(face.font.data.as_ref()));
    }

    /// Resolves the registered (or retired-but-still-live) `FontBlob` for `font_id` from `self.fonts`.
    #[doc(hidden)] pub fn mask_font_blob(&self, fonts: &FontCollection, font_id: u64) -> Option<crate::fonts::blob::FontBlob> {
        fonts.blob_by_id(font_id)
    }

    /// Trims boot-time mask snapshots, retires evicted icon keys from `masks.icons`, and retires
    /// unreferenced font blobs from `masks.fonts` while preserving every font referenced by live
    /// atlas masks, colour glyphs, or outline records.
    #[doc(hidden)] pub fn trim_masks(&mut self, atlas: &mut Atlas, fonts: &mut FontCollection, idle_rest: bool) {
        if idle_rest {
            atlas.rest_outlines();
        }
        self.masks.trim(idle_rest);
        self.masks.retain_icons(&atlas.icons);
        let has_retired = fonts.has_retired_blobs();
        if self.masks.font_hashes.is_empty() && !has_retired {
            if idle_rest && self.masks.live_fonts_scratch.capacity() > 0 {
                self.masks.live_fonts_scratch = FxHashSet::default();
            }
            return;
        }
        let mut live = std::mem::take(&mut self.masks.live_fonts_scratch);
        live.clear();
        for key in atlas.map.keys() {
            live.insert(key.font);
        }
        for key in self.color_glyphs.keys() {
            live.insert(key.font);
        }
        atlas.outlines.live_font_ids(&mut live);
        let observed = live.len();
        self.masks.retain_fonts(&live);
        if has_retired {
            fonts.retain_retired_blobs(&live);
        }
        if idle_rest && self.masks.font_hashes.is_empty() {
            self.masks.live_fonts_scratch = FxHashSet::default();
        } else {
            live.clear();
            let keep_cap = observed.saturating_mul(2).max(16);
            if live.capacity() > crate::hash_usable_cap(keep_cap) {
                live.shrink_to(keep_cap);
            }
            self.masks.live_fonts_scratch = live;
        }
    }

    /// `face`'s font's identity, worked out once.
    fn font_hash(&mut self, face: &Face) -> u64 {
        *self
            .masks
            .font_hashes
            .entry(face.font.data.id())
            .or_insert_with(|| font_identity(face.font.data.as_ref()))
    }

    /// Each frame (and each timer poll, `frame` false): takes the masks offered, and starts a
    /// write when it's due. Returns when the window should wake for the first write.
    #[doc(hidden)] pub fn mask_cache_frame(&mut self, atlas: &Atlas, fonts: &FontCollection, frame: bool) -> Option<std::time::Duration> {
        if self.masks.offered.is_none() && !matches!(self.masks.saving, Saving::Written { .. }) {
            self.masks.offered = OFFERED.get();
        }
        let &sink = SINK.get()?;
        let placed = atlas.rasterized + self.color_placed;
        let now = rune_core::time::now();
        let event = if frame { SavingEvent::Frame { now, placed } } else { SavingEvent::Poll { now, placed } };
        let mut write = false;
        let mut wake = None;
        for effect in self.masks.saving.step(event) {
            match effect {
                SavingEffect::Write => write = true,
                SavingEffect::WakeIn(after) => wake = Some(after),
            }
        }
        if matches!(self.masks.saving, Saving::Written { .. })
            && let Some(consumed) = self.masks.offered.take()
        {
            OFFERED.clear_if_same(&consumed);
        }
        if !write { return wake; }
        let Some(stamp) = build_stamp() else { return wake };
        let snapshot = self.mask_snapshot(atlas, fonts, stamp);
        let done = Arc::new(AtomicBool::new(false));
        self.masks.saving.writing(done.clone(), placed);
        let spawned = std::thread::Builder::new().name("rune-mask-cache".into()).spawn(move || {
            sink(snapshot.encode());
            done.store(true, Ordering::Release);
        });
        if spawned.is_err() { self.masks.saving = Saving::Written { at: rune_core::time::now(), placed }; }
        wake
    }

    /// What a write needs, copied: the Windfoil masks the atlas holds (their bytes, their GPU
    /// fills, or lightweight descriptors for settled `Residency::GpuMask` glyphs reconstructed off
    /// the UI thread), the outline records those fills read, the fonts, and the masks offered,
    /// kept after these.
    #[doc(hidden)] pub fn mask_snapshot(&self, atlas: &Atlas, fonts: &FontCollection, stamp: u64) -> Snapshot {
        let mut items = Vec::new();
        let mut fills = Vec::new();
        let mut gpu_coords: FxHashMap<(u64, u32, u64), Box<[i16]>> = FxHashMap::default();
        let mut apple_pipeline = None;
        for (key, residency) in atlas.map.iter() {
            if key.apple() & (WINDFOIL_KEY | DIRECT_WRITE_KEY) != WINDFOIL_KEY || !self.masks.font_hashes.contains_key(&key.font) { continue; }
            match *residency {
                Residency::Blank => items.push((*key, Item::Blank)),
                Residency::Uploaded(g) => {
                    let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                    let Some(bytes) = atlas.copy_mask_bytes(usize::from(g.page), x, y, w, h) else { continue };
                    if is_poisoned_zero_mask(w, h, &bytes) { continue; }
                    items.push((*key, Item::Bytes(Mask { w, h, left: i32::from(g.left), top: i32::from(g.top), lcd: g.lcd, color: false }, bytes)));
                }
                Residency::Pending(g, fill) | Residency::Filled(g, fill) => {
                    let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                    items.push((*key, Item::Fill(Mask { w, h, left: i32::from(g.left), top: i32::from(g.top), lcd: g.lcd, color: false }, fills.len())));
                    fills.push(QueuedFill { rect: [x, y, w, h], fill });
                }
                Residency::GpuMask(g) => {
                    let (w, h) = (u32::from(g.w), u32::from(g.h));
                    if !self.outline_coords.is_empty() {
                        let ck = (key.font, key.index(), key.coords);
                        if let std::collections::hash_map::Entry::Vacant(slot) = gpu_coords.entry(ck)
                            && let Some(c) = self.outline_coords.get(&ck)
                        {
                            slot.insert(c.clone());
                        }
                    }
                    if apple_pipeline.is_none()
                        && key.skew() == 0
                        && crate::raster::windfoil::gpu_mask_needs_cg_hint(key.apple())
                    {
                        apple_pipeline = Some(self.apple.pipeline());
                    }
                    items.push((*key, Item::GpuMask(Mask { w, h, left: i32::from(g.left), top: i32::from(g.top), lcd: g.lcd, color: false })));
                }
            }
        }
        // Colour glyphs after the masks, each its RGBA image under its `color_key`.
        for (key, glyph) in self.color_glyphs.iter() {
            if !self.masks.font_hashes.contains_key(&key.font) { continue; }
            let Some(pixels) = self.color_pixels.get(glyph.index as usize - 1) else { continue };
            let bytes = pixels.rgba();
            if bytes.len() != (glyph.w * glyph.h * 4) as usize || is_poisoned_zero_mask(glyph.w, glyph.h, &bytes) { continue; }
            items.push((*key, Item::Bytes(Mask { w: glyph.w, h: glyph.h, left: glyph.left, top: glyph.top, lcd: false, color: true }, bytes)));
        }
        // Icons, each its coverage inside its slot's one-texel border.
        let mut icons = Vec::new();
        for (key, slot) in atlas.icons.iter() {
            let Some(&stable) = self.masks.icons.get(key) else { continue };
            let Some(g) = *slot else {
                icons.push((stable, Item::Blank));
                continue;
            };
            let px = u32::from(g.w).saturating_sub(2);
            let Some(bytes) = atlas.copy_mask_bytes(usize::from(g.page), u32::from(g.x) + 1, u32::from(g.y) + 1, px, px) else { continue };
            if is_poisoned_zero_mask(px, px, &bytes) { continue; }
            icons.push((stable, Item::Bytes(Mask { w: px, h: px, left: 0, top: 0, lcd: false, color: false }, bytes)));
        }
        let (store, rebuild) = if fills.is_empty() {
            (None, None)
        } else if atlas.outlines.has_full_cpu_texels() {
            (Some(outline::OutlineStore::from_texels(atlas.outlines.used_texels().to_vec())), None)
        } else {
            let mut wanted = rune_core::HashSet::default();
            let mut hints = FxHashMap::default();
            for q in &fills {
                wanted.insert(q.fill.record);
                if q.fill.hint != 0
                    && let std::collections::hash_map::Entry::Vacant(slot) = hints.entry(q.fill.hint)
                    && let Some(bits) = atlas.outlines.hint_bits_for_record(q.fill.hint)
                {
                    slot.insert(bits);
                }
            }
            let records = atlas.outlines.collect_keys_for_records(&wanted);
            let mut coords = FxHashMap::default();
            for key in records.values() {
                let ck = (key.font, key.index, key.coords);
                if let std::collections::hash_map::Entry::Vacant(slot) = coords.entry(ck)
                    && let Some(c) = self.outline_coords.get(&ck)
                {
                    slot.insert(c.clone());
                }
            }
            (None, Some(OutlineRebuild { records, hints, coords }))
        };
        let fonts = self
            .masks
            .font_hashes
            .iter()
            .filter_map(|(&id, &hash)| fonts.blob_by_id(id).map(|blob| (id, (blob, Some(hash)))))
            .collect();
        Snapshot {
            stamp,
            items,
            icons,
            fills,
            store,
            rebuild,
            gpu_coords,
            apple_pipeline,
            fonts,
            earlier: self.masks.offered.clone(),
        }
    }
}
