//! SFNT (TTF/OTF) and TrueType Collection (`ttcf`) table materialization and assembly for decoded
//! WOFF2 streams.

use std::collections::hash_map::Entry;
use std::rc::Rc;

use rune_core::fx::FxHashMap;

use super::{
    CollectionDirectory, HEAD_CHECKSUM_MAGIC, TTC_V2, TableEntry, Woff2Error, glyf, round4,
};

#[derive(Clone)]
struct SharedBlob {
    id: usize,
    data: Rc<[u8]>,
}

enum TablePayload<'a> {
    Borrowed(&'a [u8]),
    Shared(SharedBlob),
}

impl TablePayload<'_> {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(s) => s,
            Self::Shared(b) => &b.data,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum PayloadKey {
    Entry(usize),
    Shared(usize),
}

struct MaterializedTable<'a> {
    entry_index: usize,
    tag: [u8; 4],
    data: TablePayload<'a>,
}

impl MaterializedTable<'_> {
    #[inline]
    fn payload_key(&self) -> PayloadKey {
        match &self.data {
            TablePayload::Borrowed(_) => PayloadKey::Entry(self.entry_index),
            TablePayload::Shared(b) => PayloadKey::Shared(b.id),
        }
    }
}

#[derive(Clone)]
struct CachedGlyf {
    glyf: SharedBlob,
    loca: SharedBlob,
    index_format: u16,
    x_mins: Rc<[i16]>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct HmtxCacheKey {
    hmtx_idx: usize,
    hhea_idx: usize,
    maxp_idx: usize,
    glyf_idx: usize,
    loca_idx: usize,
    /// Only participates when `glyf` is untransformed (to read `head.indexToLocFormat`).
    head_idx: Option<usize>,
}

/// Caches reconstructed transformed tables (and patched `head` tables) across fonts in a WOFF2
/// collection and enforces a strict cumulative reconstructed-bytes budget `<= max_bytes`.
struct ReconstructionCache {
    glyf: FxHashMap<(usize, usize), CachedGlyf>,
    hmtx: FxHashMap<HmtxCacheKey, SharedBlob>,
    head: FxHashMap<(usize, Option<u16>), SharedBlob>,
    charged_raw: Vec<bool>,
    used_bytes: usize,
    max_bytes: usize,
    next_id: usize,
}

impl ReconstructionCache {
    fn new(num_entries: usize, max_bytes: usize) -> Self {
        Self {
            glyf: FxHashMap::default(),
            hmtx: FxHashMap::default(),
            head: FxHashMap::default(),
            charged_raw: vec![false; num_entries],
            used_bytes: 0,
            max_bytes,
            next_id: 0,
        }
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.max_bytes.saturating_sub(self.used_bytes)
    }

    fn charge(&mut self, bytes: usize) -> Result<(), Woff2Error> {
        let next = self
            .used_bytes
            .checked_add(bytes)
            .ok_or(Woff2Error::SizeLimitExceeded { limit: self.max_bytes })?;
        if next > self.max_bytes {
            return Err(Woff2Error::SizeLimitExceeded { limit: self.max_bytes });
        }
        self.used_bytes = next;
        Ok(())
    }

    fn charge_untransformed(&mut self, entry_idx: usize, len: usize) -> Result<(), Woff2Error> {
        if !self.charged_raw[entry_idx] {
            let padded = round4(len)
                .ok_or(Woff2Error::SizeLimitExceeded { limit: self.max_bytes })?;
            self.charge(padded)?;
            self.charged_raw[entry_idx] = true;
        }
        Ok(())
    }

    fn store_shared(&mut self, bytes: Vec<u8>) -> SharedBlob {
        let id = self.next_id;
        self.next_id += 1;
        SharedBlob {
            id,
            data: Rc::from(bytes),
        }
    }

    fn get_or_reconstruct_glyf(
        &mut self,
        glyf_idx: usize,
        loca_idx: usize,
        raw_glyf: &[u8],
        loca_orig_len: usize,
    ) -> Result<CachedGlyf, Woff2Error> {
        let key = (glyf_idx, loca_idx);
        if let Some(hit) = self.glyf.get(&key) {
            return Ok(hit.clone());
        }
        let remaining = self.remaining();
        let max_bytes = self.max_bytes;
        let rg = glyf::reconstruct_glyf_and_loca(raw_glyf, loca_orig_len, remaining)
            .map_err(|e| map_size_limit(e, max_bytes))?;
        let glyf_padded = round4(rg.glyf.len())
            .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        let loca_padded = round4(rg.loca.len())
            .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        let total = glyf_padded
            .checked_add(loca_padded)
            .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        self.charge(total)?;
        let cached = CachedGlyf {
            glyf: self.store_shared(rg.glyf),
            loca: self.store_shared(rg.loca),
            index_format: rg.index_format,
            x_mins: Rc::from(rg.x_mins),
        };
        self.glyf.insert(key, cached.clone());
        Ok(cached)
    }

    fn get_or_reconstruct_hmtx(
        &mut self,
        key: HmtxCacheKey,
        raw_slices: &[&[u8]],
        cached_glyf: Option<&CachedGlyf>,
    ) -> Result<SharedBlob, Woff2Error> {
        if let Some(hit) = self.hmtx.get(&key) {
            return Ok(hit.clone());
        }
        let hhea = raw_slices[key.hhea_idx];
        let maxp = raw_slices[key.maxp_idx];
        let extracted_xmins;
        let x_mins: &[i16] = if let Some(cg) = cached_glyf {
            &cg.x_mins
        } else {
            let head_idx = key
                .head_idx
                .ok_or(Woff2Error::InvalidTransform("transformed hmtx requires head"))?;
            let head = raw_slices[head_idx];
            if head.len() < 54 || maxp.len() < 6 {
                return Err(Woff2Error::InvalidTransform("head or maxp too short for hmtx"));
            }
            let num_glyphs = usize::from(u16::from_be_bytes([maxp[4], maxp[5]]));
            let idx_fmt = u16::from_be_bytes([head[50], head[51]]);
            extracted_xmins = glyf::extract_untransformed_xmins(
                raw_slices[key.glyf_idx],
                raw_slices[key.loca_idx],
                num_glyphs,
                idx_fmt,
            )?;
            &extracted_xmins
        };
        let remaining = self.remaining();
        let max_bytes = self.max_bytes;
        let hmtx = glyf::reconstruct_hmtx(raw_slices[key.hmtx_idx], hhea, maxp, x_mins, remaining)
            .map_err(|e| map_size_limit(e, max_bytes))?;
        let padded = round4(hmtx.len())
            .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        self.charge(padded)?;
        let shared = self.store_shared(hmtx);
        self.hmtx.insert(key, shared.clone());
        Ok(shared)
    }

    fn get_or_build_head(
        &mut self,
        head_idx: usize,
        raw_head: &[u8],
        glyf_index_format: Option<u16>,
    ) -> Result<SharedBlob, Woff2Error> {
        if raw_head.len() < 54 {
            return Err(Woff2Error::InvalidHeader("head table shorter than 54 bytes"));
        }
        let key = (head_idx, glyf_index_format);
        if let Some(hit) = self.head.get(&key) {
            return Ok(hit.clone());
        }
        let padded = round4(raw_head.len())
            .ok_or(Woff2Error::SizeLimitExceeded { limit: self.max_bytes })?;
        self.charge(padded)?;
        let mut head = raw_head.to_vec();
        head[8..12].fill(0);
        if let Some(idx_fmt) = glyf_index_format {
            head[50..52].copy_from_slice(&(idx_fmt as i16).to_be_bytes());
        }
        let shared = self.store_shared(head);
        self.head.insert(key, shared.clone());
        Ok(shared)
    }
}

#[inline]
fn map_size_limit(err: Woff2Error, max_bytes: usize) -> Woff2Error {
    match err {
        Woff2Error::SizeLimitExceeded { .. } => Woff2Error::SizeLimitExceeded { limit: max_bytes },
        other => other,
    }
}

fn materialize_font_tables<'a>(
    indices: &[usize],
    entries: &[TableEntry],
    raw_slices: &[&'a [u8]],
    cache: &mut ReconstructionCache,
) -> Result<Vec<MaterializedTable<'a>>, Woff2Error> {
    let find_tag = |tag: &[u8; 4]| indices.iter().copied().find(|&i| &entries[i].tag == tag);
    let glyf_idx = find_tag(b"glyf");
    let loca_idx = find_tag(b"loca");
    let hmtx_idx = find_tag(b"hmtx");
    let hhea_idx = find_tag(b"hhea");
    let maxp_idx = find_tag(b"maxp");
    let head_idx = find_tag(b"head");

    let glyf_transformed = glyf_idx.is_some_and(|i| entries[i].transformed);
    let loca_transformed = loca_idx.is_some_and(|i| entries[i].transformed);
    if glyf_transformed != loca_transformed {
        return Err(Woff2Error::InvalidTransform("glyf and loca transform flags must match"));
    }

    let cached_glyf = if glyf_transformed {
        let g_idx = glyf_idx.ok_or(Woff2Error::InvalidTransform("missing glyf table"))?;
        let l_idx = loca_idx.ok_or(Woff2Error::InvalidTransform("missing loca table"))?;
        Some(cache.get_or_reconstruct_glyf(
            g_idx,
            l_idx,
            raw_slices[g_idx],
            entries[l_idx].orig_len,
        )?)
    } else {
        None
    };

    let cached_hmtx = if let Some(h_idx) = hmtx_idx
        && entries[h_idx].transformed
    {
        let hhea_i = hhea_idx.ok_or(Woff2Error::InvalidTransform("transformed hmtx requires hhea"))?;
        let maxp_i = maxp_idx.ok_or(Woff2Error::InvalidTransform("transformed hmtx requires maxp"))?;
        let g_idx = glyf_idx.ok_or(Woff2Error::InvalidTransform("transformed hmtx requires glyf"))?;
        let l_idx = loca_idx.ok_or(Woff2Error::InvalidTransform("transformed hmtx requires loca"))?;
        let head_for_key = if cached_glyf.is_some() {
            None
        } else {
            Some(head_idx.ok_or(Woff2Error::InvalidTransform("transformed hmtx requires head"))?)
        };
        let key = HmtxCacheKey {
            hmtx_idx: h_idx,
            hhea_idx: hhea_i,
            maxp_idx: maxp_i,
            glyf_idx: g_idx,
            loca_idx: l_idx,
            head_idx: head_for_key,
        };
        Some(cache.get_or_reconstruct_hmtx(key, raw_slices, cached_glyf.as_ref())?)
    } else {
        None
    };

    let glyf_index_format = cached_glyf.as_ref().map(|r| r.index_format);
    let (mut glyf_slot, mut loca_slot) = match cached_glyf {
        Some(rg) => (Some(rg.glyf), Some(rg.loca)),
        None => (None, None),
    };
    let mut hmtx_slot = cached_hmtx;

    let mut out = Vec::with_capacity(indices.len());
    for &idx in indices {
        let tag = entries[idx].tag;
        let data = if Some(idx) == glyf_idx
            && let Some(blob) = glyf_slot.take()
        {
            TablePayload::Shared(blob)
        } else if Some(idx) == loca_idx
            && let Some(blob) = loca_slot.take()
        {
            TablePayload::Shared(blob)
        } else if Some(idx) == hmtx_idx
            && let Some(blob) = hmtx_slot.take()
        {
            TablePayload::Shared(blob)
        } else if Some(idx) == head_idx {
            TablePayload::Shared(cache.get_or_build_head(idx, raw_slices[idx], glyf_index_format)?)
        } else {
            TablePayload::Borrowed(raw_slices[idx])
        };
        out.push(MaterializedTable {
            entry_index: idx,
            tag,
            data,
        });
    }
    // Tags are unique per font (`mod.rs` rejects duplicate tags), so the unstable sort matches.
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a.tag < b.tag);
    Ok(out)
}

pub fn assemble_single(
    flavor: u32,
    entries: &[TableEntry],
    raw_slices: &[&[u8]],
    max_bytes: usize,
) -> Result<Vec<u8>, Woff2Error> {
    let header_len = 12usize
        .checked_add(entries.len().checked_mul(16).ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?)
        .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
    let mut cache = ReconstructionCache::new(entries.len(), max_bytes);
    cache.charge(header_len)?;
    for (idx, entry) in entries.iter().enumerate() {
        if !entry.transformed && &entry.tag != b"head" {
            cache.charge_untransformed(idx, raw_slices[idx].len())?;
        }
    }
    let all_indices: Vec<usize> = (0..entries.len()).collect();
    let tables = materialize_font_tables(&all_indices, entries, raw_slices, &mut cache)?;
    assemble_sfnt(flavor, &tables, max_bytes)
}

fn assemble_sfnt(
    flavor: u32,
    tables: &[MaterializedTable<'_>],
    max_bytes: usize,
) -> Result<Vec<u8>, Woff2Error> {
    let num_tables = u16::try_from(tables.len())
        .map_err(|_| Woff2Error::InvalidHeader("too many SFNT tables"))?;
    let header_len = 12usize + usize::from(num_tables) * 16;
    let mut total_len = header_len;
    for table in tables {
        let padded = round4(table.data.as_slice().len())
            .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        total_len = total_len
            .checked_add(padded)
            .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        if total_len > max_bytes {
            return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
        }
    }

    let mut out = Vec::with_capacity(total_len);
    write_sfnt_header(&mut out, flavor, num_tables);

    let mut offset = header_len;
    let mut head_offset = None;
    let mut tables_checksum = 0u32;
    for table in tables {
        let slice = table.data.as_slice();
        if &table.tag == b"head" {
            head_offset = Some(offset);
        }
        let checksum = opentype_checksum(slice);
        tables_checksum = tables_checksum.wrapping_add(checksum);
        let off32 = u32::try_from(offset)
            .map_err(|_| Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        let len32 = u32::try_from(slice.len())
            .map_err(|_| Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        out.extend_from_slice(&table.tag);
        out.extend_from_slice(&checksum.to_be_bytes());
        out.extend_from_slice(&off32.to_be_bytes());
        out.extend_from_slice(&len32.to_be_bytes());
        offset += round4(slice.len()).ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
    }

    for table in tables {
        let slice = table.data.as_slice();
        out.extend_from_slice(slice);
        let pad = (4 - (slice.len() & 3)) & 3;
        out.resize(out.len() + pad, 0);
    }

    if let Some(h_off) = head_offset
        && h_off + 12 <= out.len()
    {
        // `header_len` (`12 + 16 * num_tables`) and every emitted table slice (4-byte zero-padded
        // above, with `head[8..12]` untouched since hashing) are 4-byte aligned, so summing the
        // header checksum with `tables_checksum` matches scanning the entire `out` buffer.
        let whole = opentype_checksum(&out[..header_len]).wrapping_add(tables_checksum);
        debug_assert_eq!(whole, opentype_checksum(&out));
        let adj = HEAD_CHECKSUM_MAGIC.wrapping_sub(whole);
        out[h_off + 8..h_off + 12].copy_from_slice(&adj.to_be_bytes());
    }

    Ok(out)
}

pub fn assemble_collection(
    coll: &CollectionDirectory,
    entries: &[TableEntry],
    raw_slices: &[&[u8]],
    max_bytes: usize,
) -> Result<Vec<u8>, Woff2Error> {
    let ttc_header_len = 12usize + coll.fonts.len() * 4 + if coll.version == TTC_V2 { 12 } else { 0 };
    let mut font_offsets = Vec::with_capacity(coll.fonts.len());
    let mut cursor_off = ttc_header_len;
    for font in &coll.fonts {
        font_offsets.push(cursor_off);
        let dir_len = 12usize + font.table_indices.len() * 16;
        cursor_off = cursor_off
            .checked_add(dir_len)
            .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        if cursor_off > max_bytes {
            return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
        }
    }

    let mut cache = ReconstructionCache::new(entries.len(), max_bytes);
    cache.charge(cursor_off)?;
    for font in &coll.fonts {
        for &idx in &font.table_indices {
            let entry = &entries[idx];
            if !entry.transformed && &entry.tag != b"head" {
                cache.charge_untransformed(idx, raw_slices[idx].len())?;
            }
        }
    }

    let mut per_font: Vec<Vec<MaterializedTable<'_>>> = Vec::with_capacity(coll.fonts.len());
    for font in &coll.fonts {
        per_font.push(materialize_font_tables(
            &font.table_indices,
            entries,
            raw_slices,
            &mut cache,
        )?);
    }

    // Deduplicate identical table payloads across fonts in the collection.
    let mut shared_offsets: FxHashMap<PayloadKey, (usize, u32, usize)> = FxHashMap::default();
    let mut payloads: Vec<&[u8]> = Vec::new();
    let mut payload_off = cursor_off;
    for tables in &per_font {
        for t in tables {
            let Entry::Vacant(slot) = shared_offsets.entry(t.payload_key()) else {
                continue;
            };
            let slice = t.data.as_slice();
            let padded = round4(slice.len())
                .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
            let next_off = payload_off
                .checked_add(padded)
                .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
            if next_off > max_bytes {
                return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
            }
            slot.insert((payload_off, opentype_checksum(slice), slice.len()));
            payloads.push(slice);
            payload_off = next_off;
        }
    }

    let mut out = Vec::with_capacity(payload_off);
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&coll.version.to_be_bytes());
    let num_fonts_u32 = u32::try_from(coll.fonts.len())
        .map_err(|_| Woff2Error::InvalidCollection("numFonts overflow"))?;
    out.extend_from_slice(&num_fonts_u32.to_be_bytes());
    for &fo in &font_offsets {
        let fo32 = u32::try_from(fo)
            .map_err(|_| Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        out.extend_from_slice(&fo32.to_be_bytes());
    }
    if coll.version == TTC_V2 {
        out.extend_from_slice(&[0u8; 12]);
    }

    for (font, tables) in coll.fonts.iter().zip(&per_font) {
        let num_tables = u16::try_from(tables.len())
            .map_err(|_| Woff2Error::InvalidCollection("too many tables in collection font"))?;
        write_sfnt_header(&mut out, font.flavor, num_tables);
        for t in tables {
            let (off, checksum, len) = shared_offsets
                .get(&t.payload_key())
                .copied()
                .ok_or(Woff2Error::InvalidCollection("missing deduplicated table offset"))?;
            let off32 = u32::try_from(off)
                .map_err(|_| Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
            let len32 = u32::try_from(len)
                .map_err(|_| Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
            out.extend_from_slice(&t.tag);
            out.extend_from_slice(&checksum.to_be_bytes());
            out.extend_from_slice(&off32.to_be_bytes());
            out.extend_from_slice(&len32.to_be_bytes());
        }
    }

    for slice in payloads {
        out.extend_from_slice(slice);
        let pad = (4 - (slice.len() & 3)) & 3;
        out.resize(out.len() + pad, 0);
    }

    Ok(out)
}

fn write_sfnt_header(out: &mut Vec<u8>, flavor: u32, num_tables: u16) {
    let max_pow2 = 1u16 << (15 - num_tables.leading_zeros());
    let search_range = max_pow2 * 16;
    let entry_selector = max_pow2.trailing_zeros() as u16;
    let range_shift = num_tables * 16 - search_range;
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
}

/// Standard OpenType big-endian 32-bit wrapping checksum over 4-byte zero-padded `data`.
pub fn opentype_checksum(data: &[u8]) -> u32 {
    let mut a0 = 0u32;
    let mut a1 = 0u32;
    let mut a2 = 0u32;
    let mut a3 = 0u32;
    let mut wide = data.chunks_exact(32);
    for c in &mut wide {
        a0 = a0.wrapping_add(u32::from_be_bytes([c[0], c[1], c[2], c[3]]));
        a1 = a1.wrapping_add(u32::from_be_bytes([c[4], c[5], c[6], c[7]]));
        a2 = a2.wrapping_add(u32::from_be_bytes([c[8], c[9], c[10], c[11]]));
        a3 = a3.wrapping_add(u32::from_be_bytes([c[12], c[13], c[14], c[15]]));
        a0 = a0.wrapping_add(u32::from_be_bytes([c[16], c[17], c[18], c[19]]));
        a1 = a1.wrapping_add(u32::from_be_bytes([c[20], c[21], c[22], c[23]]));
        a2 = a2.wrapping_add(u32::from_be_bytes([c[24], c[25], c[26], c[27]]));
        a3 = a3.wrapping_add(u32::from_be_bytes([c[28], c[29], c[30], c[31]]));
    }
    let mut sum = a0.wrapping_add(a1).wrapping_add(a2.wrapping_add(a3));
    let mut chunks = wide.remainder().chunks_exact(4);
    for c in &mut chunks {
        sum = sum.wrapping_add(u32::from_be_bytes([c[0], c[1], c[2], c[3]]));
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 4];
        tail[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(tail));
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::{
        HEAD_CHECKSUM_MAGIC, MaterializedTable, TablePayload, Woff2Error, assemble_sfnt,
        opentype_checksum,
    };

    fn reference_checksum(data: &[u8]) -> u32 {
        let mut sum = 0u32;
        let mut chunks = data.chunks_exact(4);
        for c in &mut chunks {
            sum = sum.wrapping_add(u32::from_be_bytes([c[0], c[1], c[2], c[3]]));
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut tail = [0u8; 4];
            tail[..rem.len()].copy_from_slice(rem);
            sum = sum.wrapping_add(u32::from_be_bytes(tail));
        }
        sum
    }

    #[test]
    fn opentype_checksum_matches_reference_across_lengths() {
        for len in (0usize..=67).chain([127, 128, 129, 255, 256, 257, 1024]) {
            let pattern: Vec<u8> = (0..len)
                .map(|i| (i.wrapping_mul(131).wrapping_add(len.wrapping_mul(17)) ^ 0xA5) as u8)
                .collect();
            assert_eq!(
                opentype_checksum(&pattern),
                reference_checksum(&pattern),
                "pattern len={len}",
            );

            let ones = vec![0xFFu8; len];
            assert_eq!(opentype_checksum(&ones), reference_checksum(&ones), "ones len={len}");
        }
    }

    #[test]
    fn assemble_sfnt_incremental_checksum_matches_full_scan() -> Result<(), Woff2Error> {
        let t_one = [0x11u8];
        let t_three = [0x22u8, 0x33, 0x44];
        let t_glyf: Vec<u8> = (0u8..67).map(|i| i.wrapping_mul(29) ^ 0x5A).collect();
        let mut t_head = [0x7Fu8; 54];
        t_head[8..12].fill(0);
        let t_hhea = [0xABu8; 36];
        let t_maxp = [0xFFu8; 32];
        let t_empty: [u8; 0] = [];

        let specs: [([u8; 4], &[u8]); 7] = [
            (*b"aaa1", &t_one),
            (*b"bbb3", &t_three),
            (*b"glyf", &t_glyf),
            (*b"head", &t_head),
            (*b"hhea", &t_hhea),
            (*b"maxp", &t_maxp),
            (*b"zzzz", &t_empty),
        ];
        let tables: Vec<MaterializedTable<'_>> = specs
            .iter()
            .enumerate()
            .map(|(entry_index, &(tag, slice))| MaterializedTable {
                entry_index,
                tag,
                data: TablePayload::Borrowed(slice),
            })
            .collect();

        let sfnt = assemble_sfnt(0x0001_0000, &tables, 4096)?;
        assert_eq!(sfnt.len(), 324);
        assert_eq!(reference_checksum(&sfnt), HEAD_CHECKSUM_MAGIC);

        let head_dir = 12 + 3 * 16;
        assert_eq!(&sfnt[head_dir..head_dir + 4], b"head");
        let head_off = u32::from_be_bytes([
            sfnt[head_dir + 8],
            sfnt[head_dir + 9],
            sfnt[head_dir + 10],
            sfnt[head_dir + 11],
        ]) as usize;
        assert_eq!(head_off, 200);

        let adj = u32::from_be_bytes([
            sfnt[head_off + 8],
            sfnt[head_off + 9],
            sfnt[head_off + 10],
            sfnt[head_off + 11],
        ]);
        let mut unadjusted = sfnt.clone();
        unadjusted[head_off + 8..head_off + 12].fill(0);
        assert_eq!(adj, HEAD_CHECKSUM_MAGIC.wrapping_sub(reference_checksum(&unadjusted)));

        for (i, &(tag, slice)) in specs.iter().enumerate() {
            let dir = 12 + i * 16;
            assert_eq!(&sfnt[dir..dir + 4], &tag);
            let stored = u32::from_be_bytes([
                sfnt[dir + 4],
                sfnt[dir + 5],
                sfnt[dir + 6],
                sfnt[dir + 7],
            ]);
            assert_eq!(stored, reference_checksum(slice));
        }

        let no_head = assemble_sfnt(
            0x0001_0000,
            &[MaterializedTable {
                entry_index: 0,
                tag: *b"bbb3",
                data: TablePayload::Borrowed(&t_three),
            }],
            4096,
        )?;
        assert_eq!(no_head.len(), 12 + 16 + 4);
        assert_eq!(&no_head[28..32], &[0x22, 0x33, 0x44, 0x00]);
        Ok(())
    }
}
