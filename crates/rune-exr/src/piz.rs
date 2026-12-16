//! Bounded, panic-free OpenEXR `PIZ` scanline-block decoder (bitmap LUT + canonical Huffman +
//! 2D Haar wavelet).

use alloc::vec::Vec;
use core::mem::size_of;

use crate::error::{ExrError, oom, try_alloc_filled};
use crate::types::Channel;

const BITMAP_SIZE: usize = 1 << 13;
const LUT_SIZE: usize = 1 << 16;
const HUF_ENCSIZE: usize = (1 << 16) + 1;
const HUF_MAX_BITS: usize = 58;
const HUF_DECBITS: usize = 14;
const HUF_DECSIZE: usize = 1 << HUF_DECBITS;
const HUF_DECMASK: u128 = (HUF_DECSIZE as u128) - 1;
const SHORT_ZEROCODE_RUN: u32 = 59;
const LONG_ZEROCODE_RUN: u32 = 63;
const SHORTEST_LONG_RUN: u32 = 2 + LONG_ZEROCODE_RUN - SHORT_ZEROCODE_RUN;
const LONG_BIT: u64 = 1u64 << 63;

/// Total byte footprint of the five fixed-size lookup tables allocated for a compressed `PIZ`
/// chunk (`860,168` bytes: bitmap, reverse LUT, canonical Huffman codes, 14-bit decode table, and
/// long-code bucket counts).
pub const PIZ_TABLE_BYTES: usize = BITMAP_SIZE
    + LUT_SIZE * size_of::<u16>()
    + HUF_ENCSIZE * size_of::<u64>()
    + HUF_DECSIZE * size_of::<u64>()
    + HUF_DECSIZE * size_of::<u32>();

#[derive(Clone, Copy, Debug, Default)]
struct LongCode {
    code: u64,
    lit: u32,
    len: u8,
}

#[derive(Clone, Debug)]
struct PizTables {
    bitmap: Vec<u8>,
    lut: Vec<u16>,
    hcode: Vec<u64>,
    /// Packed 14-bit lookup entries: `0` = empty; bit 63 clear = `(len << 32) | lit`;
    /// bit 63 set = `LONG_BIT | (count << 32) | start`.
    hdec: Vec<u64>,
    long_counts: Vec<u32>,
}

/// Reusable fixed-size lookup tables and `u16` staging buffer for `PIZ` decoding.
///
/// Tables are allocated lazily and atomically on the first compressed `PIZ` chunk so
/// `NONE`/`RLE`/`ZIPS`/`ZIP` decodes incur zero `PIZ` overhead and a failed allocation leaves the
/// scratch buffer clean for reuse.
#[derive(Clone, Debug, Default)]
pub(crate) struct PizScratch {
    tables: Option<PizTables>,
    long_syms: Vec<LongCode>,
    samples: Vec<u16>,
}

impl PizScratch {
    fn get_or_init_parts(
        &mut self,
        max_bytes: usize,
    ) -> Result<(&mut PizTables, &mut Vec<LongCode>, &mut Vec<u16>), ExrError> {
        let tables = match self.tables {
            Some(ref mut t) => t,
            None => self.tables.insert(PizTables {
                bitmap: try_alloc_filled(BITMAP_SIZE, 0u8, max_bytes)?,
                lut: try_alloc_filled(LUT_SIZE, 0u16, max_bytes)?,
                hcode: try_alloc_filled(HUF_ENCSIZE, 0u64, max_bytes)?,
                hdec: try_alloc_filled(HUF_DECSIZE, 0u64, max_bytes)?,
                long_counts: try_alloc_filled(HUF_DECSIZE, 0u32, max_bytes)?,
            }),
        };
        Ok((tables, &mut self.long_syms, &mut self.samples))
    }
}

struct TableBitReader<'a> {
    src: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
}

impl<'a> TableBitReader<'a> {
    #[inline]
    fn read_bits(&mut self, n: u32) -> Result<u32, ExrError> {
        while self.bits < n {
            let &byte = self.src.get(self.pos).ok_or(ExrError::UnexpectedEof)?;
            self.pos += 1;
            self.buf = (self.buf << 8) | u64::from(byte);
            self.bits += 8;
        }
        self.bits -= n;
        Ok(((self.buf >> self.bits) & ((1u64 << n) - 1)) as u32)
    }
}

fn read_le_u16(src: &[u8], pos: &mut usize) -> Result<u16, ExrError> {
    let end = pos.checked_add(2).ok_or(ExrError::UnexpectedEof)?;
    let s = src.get(*pos..end).ok_or(ExrError::UnexpectedEof)?;
    *pos = end;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_le_u32(src: &[u8], pos: &mut usize) -> Result<u32, ExrError> {
    let end = pos.checked_add(4).ok_or(ExrError::UnexpectedEof)?;
    let s = src.get(*pos..end).ok_or(ExrError::UnexpectedEof)?;
    *pos = end;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn reverse_lut_from_bitmap(bitmap: &[u8], lut: &mut [u16]) -> u16 {
    let mut k = 0usize;
    for i in 0..LUT_SIZE {
        if i == 0 || (bitmap[i >> 3] & (1u8 << (i & 7))) != 0 {
            lut[k] = i as u16;
            k += 1;
        }
    }
    if k < LUT_SIZE {
        lut[k..].fill(0);
    }
    k.saturating_sub(1) as u16
}

fn huf_unpack_enc_table(
    table_bytes: &[u8],
    im: usize,
    i_m: usize,
    hcode: &mut [u64],
) -> Result<(), ExrError> {
    hcode[im..=i_m].fill(0);
    let mut reader = TableBitReader { src: table_bytes, pos: 0, buf: 0, bits: 0 };
    let mut sym = im;
    while sym <= i_m {
        let len = reader.read_bits(6)?;
        if len >= SHORT_ZEROCODE_RUN {
            let run = if len == LONG_ZEROCODE_RUN {
                reader.read_bits(8)? + SHORTEST_LONG_RUN
            } else {
                len - SHORT_ZEROCODE_RUN + 2
            } as usize;
            let next = sym.checked_add(run).ok_or(ExrError::InvalidData)?;
            if next > i_m + 1 {
                return Err(ExrError::InvalidData);
            }
            sym = next;
        } else {
            hcode[sym] = u64::from(len);
            sym += 1;
        }
    }
    if reader.pos != table_bytes.len() {
        return Err(ExrError::TrailingData);
    }
    Ok(())
}

fn huf_canonical_code_table(hcode: &mut [u64], im: usize, i_m: usize) -> Result<(), ExrError> {
    let mut counts = [0u64; HUF_MAX_BITS + 1];
    let mut active = 0usize;
    for &len in &hcode[im..=i_m] {
        let l = len as usize;
        if l > HUF_MAX_BITS {
            return Err(ExrError::InvalidData);
        }
        if l > 0 {
            counts[l] += 1;
            active += 1;
        }
    }
    if active == 0 {
        return Err(ExrError::InvalidData);
    }

    let mut code = 0u64;
    for i in (1..=HUF_MAX_BITS).rev() {
        let sum = code.checked_add(counts[i]).ok_or(ExrError::InvalidData)?;
        if active >= 2 && (sum & 1) != 0 {
            return Err(ExrError::InvalidData);
        }
        counts[i] = code;
        code = sum >> 1;
    }
    if active >= 2 && code != 1 {
        return Err(ExrError::InvalidData);
    }

    for slot in &mut hcode[im..=i_m] {
        let l = *slot as usize;
        if l > 0 {
            let assigned = counts[l];
            counts[l] += 1;
            if assigned >= (1u64 << l) {
                return Err(ExrError::InvalidData);
            }
            *slot = (l as u64) | (assigned << 6);
        }
    }
    Ok(())
}

fn huf_build_dec_table(
    hcode: &[u64],
    im: usize,
    i_m: usize,
    hdec: &mut [u64],
    long_counts: &mut [u32],
    long_syms: &mut Vec<LongCode>,
    base_bytes: usize,
    max_bytes: usize,
) -> Result<(), ExrError> {
    hdec.fill(0);
    long_counts.fill(0);

    let mut total_long = 0usize;
    for &entry in &hcode[im..=i_m] {
        let len = (entry & 63) as usize;
        if len > HUF_DECBITS {
            let prefix = ((entry >> 6) >> (len - HUF_DECBITS)) as usize;
            long_counts[prefix] += 1;
            total_long += 1;
        }
    }

    let mut offset = 0u32;
    for (slot, count) in hdec.iter_mut().zip(long_counts.iter_mut()) {
        let c = *count;
        if c > 0 {
            *slot = LONG_BIT | (u64::from(c) << 32) | u64::from(offset);
            *count = offset;
            offset += c;
        }
    }

    let needed = total_long.checked_mul(size_of::<LongCode>()).and_then(|b| base_bytes.checked_add(b));
    match needed {
        Some(n) if n <= (isize::MAX as usize) && n <= max_bytes => {}
        Some(n) if n <= (isize::MAX as usize) => {
            return Err(ExrError::MemoryLimitExceeded { needed: Some(n), max: max_bytes });
        }
        _ => return Err(ExrError::MemoryLimitExceeded { needed: None, max: max_bytes }),
    }
    long_syms.clear();
    if total_long > long_syms.capacity() {
        long_syms.try_reserve_exact(total_long).map_err(|_| oom())?;
    }
    long_syms.resize(total_long, LongCode::default());

    for (sym, &entry) in hcode.iter().enumerate().take(i_m + 1).skip(im) {
        let len = (entry & 63) as usize;
        if len == 0 {
            continue;
        }
        let code = entry >> 6;
        if len > HUF_DECBITS {
            let prefix = (code >> (len - HUF_DECBITS)) as usize;
            let dst_idx = long_counts[prefix] as usize;
            long_counts[prefix] += 1;
            long_syms[dst_idx] = LongCode { code, lit: sym as u32, len: len as u8 };
        } else {
            let shift = HUF_DECBITS - len;
            let start = (code as usize) << shift;
            let span = 1usize << shift;
            let packed = ((len as u64) << 32) | (sym as u64);
            for slot in &mut hdec[start..start + span] {
                if *slot != 0 {
                    return Err(ExrError::InvalidData);
                }
                *slot = packed;
            }
        }
    }
    Ok(())
}

fn huf_decode(
    data: &[u8],
    n_bits: usize,
    rlc: u32,
    hdec: &[u64],
    long_syms: &[LongCode],
    out: &mut [u16],
) -> Result<(), ExrError> {
    let n_bytes = n_bits.div_ceil(8);
    if n_bytes > data.len() {
        return Err(ExrError::UnexpectedEof);
    }
    if n_bytes < data.len() {
        return Err(ExrError::TrailingData);
    }
    let rem_bits = n_bits & 7;
    let last_bits = if rem_bits == 0 { 8 } else { rem_bits };
    let last_shift = 8 - last_bits;

    let mut byte_pos = 0usize;
    let mut bits_buf: u128 = 0;
    let mut lc: usize = 0;
    let mut out_pos = 0usize;

    let refill = |byte_pos: &mut usize, bits_buf: &mut u128, lc: &mut usize| {
        while *lc <= 120 && *byte_pos < n_bytes {
            let b = data[*byte_pos];
            *byte_pos += 1;
            if *byte_pos == n_bytes && rem_bits != 0 {
                *bits_buf = (*bits_buf << last_bits) | u128::from(b >> last_shift);
                *lc += last_bits;
            } else {
                *bits_buf = (*bits_buf << 8) | u128::from(b);
                *lc += 8;
            }
        }
    };

    while out_pos < out.len() {
        if lc < HUF_MAX_BITS && byte_pos < n_bytes {
            refill(&mut byte_pos, &mut bits_buf, &mut lc);
        }
        if lc == 0 {
            return Err(ExrError::UnexpectedEof);
        }
        let idx = if lc >= HUF_DECBITS {
            ((bits_buf >> (lc - HUF_DECBITS)) & HUF_DECMASK) as usize
        } else {
            ((bits_buf << (HUF_DECBITS - lc)) & HUF_DECMASK) as usize
        };
        let entry = hdec[idx];
        if entry == 0 {
            return Err(ExrError::InvalidData);
        }

        let lit = if (entry & LONG_BIT) == 0 {
            let len = ((entry >> 32) & 0xFF) as usize;
            if len > lc {
                return Err(ExrError::UnexpectedEof);
            }
            lc -= len;
            entry as u32
        } else {
            let start = entry as u32 as usize;
            let count = ((entry >> 32) & 0x7FFF_FFFF) as usize;
            let mut found = None;
            for cand in &long_syms[start..start + count] {
                let len = usize::from(cand.len);
                if len <= lc {
                    let mask = (1u128 << len) - 1;
                    if ((bits_buf >> (lc - len)) & mask) == u128::from(cand.code) {
                        lc -= len;
                        found = Some(cand.lit);
                        break;
                    }
                }
            }
            found.ok_or(ExrError::InvalidData)?
        };

        if lit == rlc {
            if lc < 8 && byte_pos < n_bytes {
                refill(&mut byte_pos, &mut bits_buf, &mut lc);
            }
            if lc < 8 || out_pos == 0 {
                return Err(ExrError::InvalidData);
            }
            lc -= 8;
            let repeat = ((bits_buf >> lc) & 0xFF) as usize;
            let end = out_pos.checked_add(repeat).ok_or(ExrError::InvalidData)?;
            if end > out.len() {
                return Err(ExrError::InvalidData);
            }
            let prev = out[out_pos - 1];
            out[out_pos..end].fill(prev);
            out_pos = end;
        } else {
            out[out_pos] = u16::try_from(lit).map_err(|_| ExrError::InvalidData)?;
            out_pos += 1;
        }
    }
    if lc != 0 || byte_pos != n_bytes {
        return Err(ExrError::TrailingData);
    }

    Ok(())
}

#[inline]
fn wdec14(l: u16, h: u16) -> (u16, u16) {
    let ls = i32::from(l as i16);
    let hi = i32::from(h as i16);
    let ai = ls + (hi & 1) + (hi >> 1);
    (ai as u16, (ai - hi) as u16)
}

#[inline]
fn wdec16(l: u16, h: u16) -> (u16, u16) {
    let m = i32::from(l);
    let d = i32::from(h);
    let bb = (m - (d >> 1)) & 0xFFFF;
    let aa = (d + bb - 0x8000) & 0xFFFF;
    (aa as u16, bb as u16)
}

fn wav2_decode(buf: &mut [u16], base: usize, nx: usize, ox: usize, ny: usize, oy: usize, max_val: u16) {
    let n = nx.min(ny);
    if n == 0 {
        return;
    }
    let wdec = if max_val < (1 << 14) { wdec14 } else { wdec16 };
    let mut p = 1usize;
    while p <= n {
        let Some(next) = p.checked_shl(1) else { break };
        p = next;
    }
    let mut p2 = p >> 1;
    p = p2 >> 1;

    while p >= 1 {
        let mut py = 0usize;
        while py + p2 <= ny {
            let mut px = 0usize;
            while px + p2 <= nx {
                let i00 = base + py * oy + px * ox;
                let i10 = i00 + p * ox;
                let i01 = i00 + p * oy;
                let i11 = i01 + p * ox;
                let (t00, t01) = wdec(buf[i00], buf[i01]);
                let (t10, t11) = wdec(buf[i10], buf[i11]);
                let (r00, r10) = wdec(t00, t10);
                let (r01, r11) = wdec(t01, t11);
                buf[i00] = r00;
                buf[i10] = r10;
                buf[i01] = r01;
                buf[i11] = r11;
                px += p2;
            }
            if (nx & p) != 0 {
                let i00 = base + py * oy + px * ox;
                let i01 = i00 + p * oy;
                (buf[i00], buf[i01]) = wdec(buf[i00], buf[i01]);
            }
            py += p2;
        }
        if (ny & p) != 0 {
            let mut px = 0usize;
            while px + p2 <= nx {
                let i00 = base + py * oy + px * ox;
                let i10 = i00 + p * ox;
                (buf[i00], buf[i10]) = wdec(buf[i00], buf[i10]);
                px += p2;
            }
        }
        p2 = p;
        p >>= 1;
    }
}

/// Decompresses a `PIZ`-compressed scanline chunk into `out` (scanline-major, channel-major,
/// little-endian bytes).
pub(crate) fn decompress_piz(
    packed: &[u8],
    width: usize,
    lines_in_chunk: usize,
    channels: &[Channel],
    out: &mut [u8],
    scratch: &mut PizScratch,
    max_bytes: usize,
) -> Result<(), ExrError> {
    if out.len() % 2 != 0 || out.len() > max_bytes {
        return Err(ExrError::InvalidData);
    }
    let samples_bytes = out.len();
    let total_u16 = samples_bytes / 2;
    let base_bytes = match PIZ_TABLE_BYTES.checked_add(samples_bytes) {
        Some(n) if n <= (isize::MAX as usize) && n <= max_bytes => n,
        Some(n) if n <= (isize::MAX as usize) => {
            return Err(ExrError::MemoryLimitExceeded { needed: Some(n), max: max_bytes });
        }
        _ => return Err(ExrError::MemoryLimitExceeded { needed: None, max: max_bytes }),
    };

    let mut pos = 0usize;
    let min_nz = read_le_u16(packed, &mut pos)? as usize;
    let max_nz = read_le_u16(packed, &mut pos)? as usize;
    // Allow empty-bitmap sentinels: (8191, 0) from OpenEXR's ImfPizCompressor and (8192, 0).
    let is_empty_sentinel = max_nz == 0 && (min_nz == BITMAP_SIZE || min_nz == BITMAP_SIZE - 1);
    if !is_empty_sentinel && (min_nz > max_nz || max_nz >= BITMAP_SIZE) {
        return Err(ExrError::InvalidData);
    }

    let bitmap_slice = if min_nz <= max_nz {
        let len = max_nz - min_nz + 1;
        let end = pos.checked_add(len).ok_or(ExrError::UnexpectedEof)?;
        let slice = packed.get(pos..end).ok_or(ExrError::UnexpectedEof)?;
        pos = end;
        Some(slice)
    } else {
        None
    };

    let huf_len = usize::try_from(read_le_u32(packed, &mut pos)? as i32)
        .map_err(|_| ExrError::InvalidData)?;
    let huf_end = pos.checked_add(huf_len).ok_or(ExrError::UnexpectedEof)?;
    let huf = packed.get(pos..huf_end).ok_or(ExrError::UnexpectedEof)?;
    if huf_end != packed.len() {
        return Err(ExrError::TrailingData);
    }

    let mut hpos = 0usize;
    let im = read_le_u32(huf, &mut hpos)? as usize;
    let i_m = read_le_u32(huf, &mut hpos)? as usize;
    let table_len = read_le_u32(huf, &mut hpos)? as usize;
    let n_bits = read_le_u32(huf, &mut hpos)? as usize;
    let _reserved = read_le_u32(huf, &mut hpos)?;
    if im >= HUF_ENCSIZE || i_m >= HUF_ENCSIZE || im > i_m {
        return Err(ExrError::InvalidData);
    }
    let table_end = hpos.checked_add(table_len).ok_or(ExrError::UnexpectedEof)?;
    let table_bytes = huf.get(hpos..table_end).ok_or(ExrError::UnexpectedEof)?;
    let huf_data = &huf[table_end..];
    let n_bytes = n_bits.div_ceil(8);
    if n_bytes > huf_data.len() {
        return Err(ExrError::UnexpectedEof);
    }
    if n_bytes != huf_data.len() {
        return Err(ExrError::TrailingData);
    }

    let (tables, long_syms, samples) = scratch.get_or_init_parts(max_bytes)?;
    tables.bitmap.fill(0);
    if let Some(slice) = bitmap_slice {
        tables.bitmap[min_nz..=max_nz].copy_from_slice(slice);
    }
    let max_val = reverse_lut_from_bitmap(&tables.bitmap, &mut tables.lut);

    samples.clear();
    if total_u16 > samples.capacity() {
        samples.try_reserve_exact(total_u16).map_err(|_| oom())?;
    }
    samples.resize(total_u16, 0u16);

    huf_unpack_enc_table(table_bytes, im, i_m, &mut tables.hcode)?;
    huf_canonical_code_table(&mut tables.hcode, im, i_m)?;
    huf_build_dec_table(
        &tables.hcode,
        im,
        i_m,
        &mut tables.hdec,
        &mut tables.long_counts,
        long_syms,
        base_bytes,
        max_bytes,
    )?;
    huf_decode(huf_data, n_bits, i_m as u32, &tables.hdec, long_syms, samples)?;

    let mut ch_base = 0usize;
    for ch in channels {
        let stride = ch.pixel_type.u16_count();
        for lane in 0..stride {
            wav2_decode(
                samples,
                ch_base + lane,
                width,
                stride,
                lines_in_chunk,
                width * stride,
                max_val,
            );
        }
        ch_base += width * lines_in_chunk * stride;
    }

    let mut dst_pos = 0usize;
    for y in 0..lines_in_chunk {
        let mut base = 0usize;
        for ch in channels {
            let row_u16 = width * ch.pixel_type.u16_count();
            let src_start = base + y * row_u16;
            for &sym in &samples[src_start..src_start + row_u16] {
                if sym > max_val {
                    return Err(ExrError::InvalidData);
                }
                let le = tables.lut[usize::from(sym)].to_le_bytes();
                out[dst_pos] = le[0];
                out[dst_pos + 1] = le[1];
                dst_pos += 2;
            }
            base += row_u16 * lines_in_chunk;
        }
    }
    Ok(())
}
