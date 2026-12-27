//! Read and write the versioned mask cache table and its pixel payload.

use super::{
    BUDGET, ENTRY_BYTES, Entry, FORMAT, ICON_FONT, Item, KEY_BYTES, MAGIC, Mask, MaskCache,
    Snapshot, StableKey, font_identity, is_poisoned_zero_mask,
};
use crate::{FxHashMap, FxHashSet, GlyphKey, HashMap, QueuedFill, outline};
use rune_font::FontRef;

impl StableKey {
    #[doc(hidden)] pub fn put(&self, out: &mut Vec<u8>) {
        let k = self.0;
        let glyph = if k.font == ICON_FONT { (k.coords >> 32) as u32 } else { k.glyph() };
        out.extend_from_slice(&k.font.to_le_bytes());
        out.extend_from_slice(&k.coords.to_le_bytes());
        for v in [k.index(), glyph, k.size, k.dilation] { out.extend_from_slice(&v.to_le_bytes()); }
        out.extend_from_slice(&[k.subpx(), k.subpy(), k.apple(), k.skew(), u8::from(k.bold()), u8::from(k.color()), 0, 0]);
    }

    #[doc(hidden)] pub fn read(b: &[u8]) -> Option<StableKey> {
        let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap_or_default());
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap_or_default());
        let (font, coords, index, glyph, size, dilation) = (u64_at(0), u64_at(8), u32_at(16), u32_at(20), u32_at(24), u32_at(28));
        let (subpx, subpy, apple, skew, bold, color) = (b[32], b[33], b[34], b[35], b[36] != 0, b[37] != 0);
        if index > u32::from(u16::MAX) || subpx > GlyphKey::MAX_SUBPX || subpy > GlyphKey::MAX_SUBPY || skew > GlyphKey::MAX_SKEW {
            return None;
        }
        let packed_glyph = if font == ICON_FONT {
            if glyph != (coords >> 32) as u32 { return None; }
            glyph & GlyphKey::MAX_GLYPH
        } else if glyph <= GlyphKey::MAX_GLYPH {
            glyph
        } else {
            return None;
        };
        Some(StableKey(GlyphKey::from_raw(font, index, packed_glyph, size, coords, subpx, subpy, dilation, apple, skew, bold, color)))
    }
}

#[doc(hidden)] pub fn decode(bytes: &[u8], stamp: Option<u64>) -> Option<MaskCache> {
    let stamp = stamp?;
    let rest = bytes.strip_prefix(&MAGIC)?;
    let u32_at = |b: &[u8], i: usize| b.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    if u32_at(rest, 0)? != FORMAT || rest.get(4..12)? != stamp.to_le_bytes() { return None; }
    let count = u32_at(rest, 12)? as usize;
    // A count or an entry larger than the bytes that hold it is no cache: a corrupt or hostile
    // file must not overflow the table's or a mask's size and be read as something it isn't.
    let table_len = count.checked_mul(ENTRY_BYTES)?;
    let data_at = 16usize.checked_add(table_len)?;
    let table = rest.get(16..data_at)?;
    let data = rest.get(data_at..)?.to_vec();
    let mut entries = HashMap::with_capacity_and_hasher(count, Default::default());
    let table = table.as_chunks::<ENTRY_BYTES>().0;
    // Bytes follow in the table's order.
    let mut offset = 0usize;
    for e in table {
        let at = |i: usize| u32_at(e, KEY_BYTES + i).unwrap_or_default();
        let (wl, h, left, top) = (at(0), at(4), at(8) as i32, at(12) as i32);
        let (w, lcd, color) = (wl & 0x3fff_ffff, wl >> 31 != 0, wl >> 30 & 1 != 0);
        // A mask wider or taller than an atlas page is no cache, whatever the file claims.
        if w > crate::atlas::ATLAS_SIZE || h > crate::atlas::ATLAS_SIZE { return None; }
        let len = (w as usize).saturating_mul(h as usize).saturating_mul(if color { 4 } else { 1 });
        let next = offset.checked_add(len)?;
        let slice = data.get(offset..next)?;
        if !is_poisoned_zero_mask(w, h, slice)
            && let (Ok(left), Ok(top), Ok(at_u32), Some(key)) = (i16::try_from(left), i16::try_from(top), u32::try_from(offset), StableKey::read(&e[..KEY_BYTES]))
        {
            entries.insert(key, Entry::new(at_u32, w as u16, h as u16, left, top, lcd, color));
        }
        offset = next;
    }
    let color = entries.values().any(|e| e.color());
    if offset != data.len() {
        return None;
    }
    let mut gauge = crate::atlas::cache_gauge::CacheLease::default();
    let held = entries.capacity().saturating_mul(std::mem::size_of::<(StableKey, Entry)>())
        .saturating_add(data.capacity());
    gauge.set(held);
    Some(MaskCache { entries, data, color, _gauge: gauge })
}

fn push_entry(
    budget: usize,
    seen: &mut FxHashSet<StableKey>,
    table: &mut Vec<u8>,
    data: &mut Vec<u8>,
    key: StableKey,
    m: Option<Mask>,
    bytes: &[u8],
) {
    let m = m.unwrap_or(Mask { w: 0, h: 0, left: 0, top: 0, lcd: false, color: false });
    if is_poisoned_zero_mask(m.w, m.h, bytes)
        || i16::try_from(m.left).is_err()
        || i16::try_from(m.top).is_err()
        || table.len().saturating_add(ENTRY_BYTES).saturating_add(data.len()).saturating_add(bytes.len()) > budget
        || !seen.insert(key)
    {
        return;
    }
    key.put(table);
    for v in [m.w | (u32::from(m.lcd) << 31) | (u32::from(m.color) << 30), m.h, m.left as u32, m.top as u32] {
        table.extend_from_slice(&v.to_le_bytes());
    }
    data.extend_from_slice(bytes);
}

impl Snapshot {
    /// The cache's bytes: the masks in use (the GPU's filled or reconstructed here), then earlier
    /// ones not among them, until [`BUDGET`].
    #[doc(hidden)] pub fn encode(self) -> Vec<u8> {
        self.encode_inner(BUDGET, None)
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn encode_with_budget_counted(self, budget: usize) -> (Vec<u8>, usize) {
        let mut reconstructed = 0usize;
        let bytes = self.encode_inner(budget, Some(&mut reconstructed));
        (bytes, reconstructed)
    }

    fn encode_inner(mut self, budget: usize, mut gpu_reconstructed: Option<&mut usize>) -> Vec<u8> {
        let mut filled_bytes: Vec<u8> = Vec::new();
        let mut filled_ranges: Vec<(usize, usize)> = vec![(0, 0); self.fills.len()];
        let mut active_indices: Option<Vec<usize>> = None;
        let mut active_fills: Vec<QueuedFill> = Vec::new();
        if self.store.is_none()
            && let Some(rebuild) = self.rebuild.take()
        {
            let mut local = outline::OutlineStore::default();
            let mut rec_map: FxHashMap<u32, u32> = FxHashMap::default();
            let mut hint_map: FxHashMap<u32, u32> = FxHashMap::default();
            for (old_hint, bits) in rebuild.hints {
                let new_hint = local.push_hint_bits(bits);
                if new_hint != 0 {
                    hint_map.insert(old_hint, new_hint);
                }
            }
            outline::with_texel_scratch(|texel_scratch| {
                for (old_rec, key) in rebuild.records {
                    if crate::fonts::WEB_PLATFORM_TEXT { continue; }
                    let Some((blob, _)) = self.fonts.get(&key.font) else { continue };
                    let Ok(font_ref) = FontRef::from_index(blob.as_ref(), key.index) else { continue };
                    let coords: &[i16] = rebuild
                        .coords
                        .get(&(key.font, key.index, key.coords))
                        .map_or(&[], |c| c.as_ref());
                    let hinting = outline::Hinting::from_key(key.hinted);
                    if let outline::Found::Outline(g) = local.glyph_with(key, texel_scratch, |buf| {
                        outline::extract_into(&font_ref, key.font, key.index, coords, key.glyph as u16, key.skew, hinting, buf)
                    }) {
                        rec_map.insert(old_rec, g.record);
                    }
                }
            });
            let mut idx_map = Vec::with_capacity(self.fills.len());
            for (orig_idx, q) in self.fills.iter().enumerate() {
                let Some(&record) = rec_map.get(&q.fill.record) else { continue };
                let hint = if q.fill.hint == 0 {
                    0
                } else {
                    let Some(&h) = hint_map.get(&q.fill.hint) else { continue };
                    h
                };
                idx_map.push(orig_idx);
                active_fills.push(QueuedFill { rect: q.rect, fill: crate::atlas::fill::Fill { record, hint, ..q.fill } });
            }
            active_indices = Some(idx_map);
            self.store = Some(local);
        }
        if let Some(store) = self.store.take() {
            let fills_slice: &[QueuedFill] = if active_indices.is_some() { &active_fills } else { &self.fills };
            if !fills_slice.is_empty() {
                if let Some(total) = fills_slice.iter().try_fold(0usize, |acc, q| {
                    acc.checked_add((q.rect[2] as usize).checked_mul(q.rect[3] as usize)?)
                }) {
                    filled_bytes.reserve_exact(total);
                }
                let mut groups = outline::RowGroupsScratch::default();
                let mut offsets: Vec<usize> = Vec::new();
                outline::share_rows_into(fills_slice, &mut groups);
                for group in groups.iter() {
                    outline::fill_shared_arena::<outline::F8>(&store, fills_slice, group, &mut filled_bytes, &mut offsets, None);
                    for (k, &i) in group.iter().enumerate() {
                        let dst = active_indices.as_ref().map_or(i as usize, |m| m[i as usize]);
                        filled_ranges[dst] = (offsets[k], offsets[k + 1]);
                    }
                }
            }
        }
        let font = |id: u64| self.fonts.get(&id).map(|(blob, hash)| hash.unwrap_or_else(|| font_identity(blob.as_ref())));
        let mut sums: FxHashMap<u64, u64> = FxHashMap::default();
        let mut table = Vec::new();
        let mut data = Vec::new();
        let mut seen = FxHashSet::default();
        let mut gpu_scratch = crate::raster::windfoil::GpuMaskScratch::default();
        for (key, item) in &self.items {
            if table.len().saturating_add(ENTRY_BYTES).saturating_add(data.len()) > budget {
                break;
            }
            let hash = match sums.entry(key.font) {
                std::collections::hash_map::Entry::Occupied(occ) => *occ.get(),
                std::collections::hash_map::Entry::Vacant(vac) => {
                    let Some(h) = font(key.font) else { continue };
                    *vac.insert(h)
                }
            };
            let stable = match item {
                Item::Bytes(m, _) if m.color => StableKey::color(key, hash),
                _ => StableKey::of(key, hash),
            };
            match item {
                Item::Blank => push_entry(budget, &mut seen, &mut table, &mut data, stable, None, &[]),
                Item::Bytes(m, bytes) => push_entry(budget, &mut seen, &mut table, &mut data, stable, Some(*m), bytes),
                Item::Fill(m, i) => {
                    let (start, end) = filled_ranges[*i];
                    let bytes = &filled_bytes[start..end];
                    if bytes.len() == (m.w as usize).saturating_mul(m.h as usize) {
                        push_entry(budget, &mut seen, &mut table, &mut data, stable, Some(*m), bytes);
                    }
                }
                Item::GpuMask(m) => {
                    let Some(need) = (m.w as usize).checked_mul(m.h as usize) else { continue };
                    if i16::try_from(m.left).is_err()
                        || i16::try_from(m.top).is_err()
                        || table.len().saturating_add(ENTRY_BYTES).saturating_add(data.len()).saturating_add(need) > budget
                        || seen.contains(&stable)
                    {
                        continue;
                    }
                    let Some((blob, _)) = self.fonts.get(&key.font) else { continue };
                    let coords: &[i16] = self
                        .gpu_coords
                        .get(&(key.font, key.index(), key.coords))
                        .map_or(&[], |c| c.as_ref());
                    if let Some(count) = gpu_reconstructed.as_deref_mut() {
                        *count += 1;
                    }
                    if crate::raster::windfoil::reconstruct_gpu_mask_with_scratch(
                        &mut gpu_scratch,
                        key,
                        m.w,
                        m.h,
                        m.lcd,
                        blob.as_ref(),
                        coords,
                        self.apple_pipeline,
                    ) {
                        push_entry(budget, &mut seen, &mut table, &mut data, stable, Some(*m), &gpu_scratch.bytes);
                    }
                }
            }
        }
        for (key, item) in &self.icons {
            if table.len().saturating_add(ENTRY_BYTES).saturating_add(data.len()) > budget {
                break;
            }
            match item {
                Item::Blank => push_entry(budget, &mut seen, &mut table, &mut data, *key, None, &[]),
                Item::Bytes(m, bytes) => push_entry(budget, &mut seen, &mut table, &mut data, *key, Some(*m), bytes),
                Item::Fill(..) | Item::GpuMask(..) => {}
            }
        }
        if let Some(earlier) = &self.earlier {
            for (key, e) in &earlier.entries {
                if table.len().saturating_add(ENTRY_BYTES).saturating_add(data.len()) > budget {
                    break;
                }
                let bytes = &earlier.data[e.range()];
                push_entry(
                    budget,
                    &mut seen,
                    &mut table,
                    &mut data,
                    *key,
                    Some(Mask {
                        w: u32::from(e.w),
                        h: u32::from(e.h),
                        left: i32::from(e.left),
                        top: i32::from(e.top),
                        lcd: e.lcd(),
                        color: e.color(),
                    }),
                    bytes,
                );
            }
        }
        let count = (table.len() / ENTRY_BYTES) as u32;
        let mut out = Vec::with_capacity(8 + 16 + table.len() + data.len());
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&FORMAT.to_le_bytes());
        out.extend_from_slice(&self.stamp.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&table);
        out.extend_from_slice(&data);
        out
    }
}
