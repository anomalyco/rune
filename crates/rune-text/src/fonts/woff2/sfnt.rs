//! SFNT (TTF/OTF) and TrueType Collection (`ttcf`) table materialization and assembly for decoded
//! WOFF2 streams.

use super::{
    CollectionDirectory, HEAD_CHECKSUM_MAGIC, TTC_V2, TableEntry, Woff2Error, glyf, round4,
};

enum TablePayload<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
}

impl TablePayload<'_> {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(v) => v.as_slice(),
        }
    }
}

pub(super) struct MaterializedTable<'a> {
    entry_index: usize,
    tag: [u8; 4],
    data: TablePayload<'a>,
}

pub(super) fn materialize_font_tables<'a>(
    indices: &[usize],
    entries: &[TableEntry],
    raw_slices: &[&'a [u8]],
    max_bytes: usize,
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

    let mut reconstructed_glyf = None;
    if glyf_transformed {
        let g_idx = glyf_idx.ok_or(Woff2Error::InvalidTransform("missing glyf table"))?;
        let l_idx = loca_idx.ok_or(Woff2Error::InvalidTransform("missing loca table"))?;
        reconstructed_glyf = Some(glyf::reconstruct_glyf_and_loca(
            raw_slices[g_idx],
            entries[l_idx].orig_len,
            max_bytes,
        )?);
    }

    let reconstructed_hmtx = if let Some(h_idx) = hmtx_idx
        && entries[h_idx].transformed
    {
        let hhea = raw_slices[hhea_idx.ok_or(Woff2Error::InvalidTransform("transformed hmtx requires hhea"))?];
        let maxp = raw_slices[maxp_idx.ok_or(Woff2Error::InvalidTransform("transformed hmtx requires maxp"))?];
        let x_mins = if let Some(ref rg) = reconstructed_glyf {
            rg.x_mins.clone()
        } else {
            let g_idx = glyf_idx.ok_or(Woff2Error::InvalidTransform("transformed hmtx requires glyf"))?;
            let l_idx = loca_idx.ok_or(Woff2Error::InvalidTransform("transformed hmtx requires loca"))?;
            let head = raw_slices[head_idx.ok_or(Woff2Error::InvalidTransform("transformed hmtx requires head"))?];
            if head.len() < 54 || maxp.len() < 6 {
                return Err(Woff2Error::InvalidTransform("head or maxp too short for hmtx"));
            }
            let num_glyphs = usize::from(u16::from_be_bytes([maxp[4], maxp[5]]));
            let idx_fmt = u16::from_be_bytes([head[50], head[51]]);
            glyf::extract_untransformed_xmins(raw_slices[g_idx], raw_slices[l_idx], num_glyphs, idx_fmt)?
        };
        Some(glyf::reconstruct_hmtx(raw_slices[h_idx], hhea, maxp, &x_mins, max_bytes)?)
    } else {
        None
    };

    let mut glyf_index_format = reconstructed_glyf.as_ref().map(|r| r.index_format);
    let (mut glyf_slot, mut loca_slot) = match reconstructed_glyf {
        Some(rg) => (Some(rg.glyf), Some(rg.loca)),
        None => (None, None),
    };
    let mut hmtx_slot = reconstructed_hmtx;

    let mut out = Vec::with_capacity(indices.len());
    for &idx in indices {
        let tag = entries[idx].tag;
        let data = if Some(idx) == glyf_idx
            && let Some(bytes) = glyf_slot.take()
        {
            TablePayload::Owned(bytes)
        } else if Some(idx) == loca_idx
            && let Some(bytes) = loca_slot.take()
        {
            TablePayload::Owned(bytes)
        } else if Some(idx) == hmtx_idx
            && let Some(bytes) = hmtx_slot.take()
        {
            TablePayload::Owned(bytes)
        } else if Some(idx) == head_idx {
            let raw = raw_slices[idx];
            if raw.len() < 54 {
                return Err(Woff2Error::InvalidHeader("head table shorter than 54 bytes"));
            }
            let mut head = raw.to_vec();
            head[8..12].fill(0);
            if let Some(idx_fmt) = glyf_index_format.take() {
                head[50..52].copy_from_slice(&(idx_fmt as i16).to_be_bytes());
            }
            TablePayload::Owned(head)
        } else {
            TablePayload::Borrowed(raw_slices[idx])
        };
        out.push(MaterializedTable {
            entry_index: idx,
            tag,
            data,
        });
    }
    out.sort_by_key(|t| t.tag);
    Ok(out)
}

pub(super) fn assemble_sfnt(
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
    for table in tables {
        let slice = table.data.as_slice();
        if &table.tag == b"head" {
            head_offset = Some(offset);
        }
        let checksum = opentype_checksum(slice);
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
        let whole = opentype_checksum(&out);
        let adj = HEAD_CHECKSUM_MAGIC.wrapping_sub(whole);
        out[h_off + 8..h_off + 12].copy_from_slice(&adj.to_be_bytes());
    }

    Ok(out)
}

pub(super) fn assemble_collection(
    coll: &CollectionDirectory,
    entries: &[TableEntry],
    raw_slices: &[&[u8]],
    max_bytes: usize,
) -> Result<Vec<u8>, Woff2Error> {
    let mut per_font: Vec<Vec<MaterializedTable<'_>>> = Vec::with_capacity(coll.fonts.len());
    for font in &coll.fonts {
        per_font.push(materialize_font_tables(
            &font.table_indices,
            entries,
            raw_slices,
            max_bytes,
        )?);
    }

    let ttc_header_len = 12usize + coll.fonts.len() * 4 + if coll.version == TTC_V2 { 12 } else { 0 };
    let mut font_offsets = Vec::with_capacity(coll.fonts.len());
    let mut cursor_off = ttc_header_len;
    for tables in &per_font {
        font_offsets.push(cursor_off);
        let dir_len = 12usize + tables.len() * 16;
        cursor_off = cursor_off
            .checked_add(dir_len)
            .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        if cursor_off > max_bytes {
            return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
        }
    }

    // Deduplicate identical table payloads across fonts in the collection by entry index.
    let mut shared_offsets: Vec<Option<(usize, u32, usize)>> = vec![None; entries.len()];
    let mut payloads: Vec<&[u8]> = Vec::new();
    let mut payload_off = cursor_off;
    for tables in &per_font {
        for t in tables {
            if shared_offsets[t.entry_index].is_some() {
                continue;
            }
            let slice = t.data.as_slice();
            let padded = round4(slice.len())
                .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
            let next_off = payload_off
                .checked_add(padded)
                .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
            if next_off > max_bytes {
                return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
            }
            shared_offsets[t.entry_index] = Some((payload_off, opentype_checksum(slice), slice.len()));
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
            let (off, checksum, len) = shared_offsets[t.entry_index]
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
pub(super) fn opentype_checksum(data: &[u8]) -> u32 {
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
