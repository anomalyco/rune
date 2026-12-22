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
pub(crate) const HUF_DECBITS: usize = 14;
pub(crate) const HUF_DECSIZE: usize = 1 << HUF_DECBITS;
const SHORT_ZEROCODE_RUN: u32 = 59;
const LONG_ZEROCODE_RUN: u32 = 63;
const SHORTEST_LONG_RUN: u32 = 2 + LONG_ZEROCODE_RUN - SHORT_ZEROCODE_RUN;
const LONG_BIT: u64 = 1u64 << 63;
const SPECIAL_BIT: u64 = 1u64 << 62;
const FAST_SKIP_MASK: u64 = LONG_BIT | SPECIAL_BIT | 0xFFFF_0000u64;

/// Total byte footprint of the five fixed-size lookup tables allocated for a compressed `PIZ`
/// chunk (`860,168` bytes: bitmap, reverse LUT, canonical Huffman codes, 14-bit decode table, and
/// long-code bucket counts).
pub const PIZ_TABLE_BYTES: usize = BITMAP_SIZE
    + LUT_SIZE * size_of::<u16>()
    + HUF_ENCSIZE * size_of::<u64>()
    + HUF_DECSIZE * size_of::<u64>()
    + HUF_DECSIZE * size_of::<u32>();

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LongCode {
    code: u64,
    lit: u32,
    len: u8,
}

#[derive(Clone, Debug)]
struct PizTables {
    /// Kept to preserve [`PIZ_TABLE_BYTES`]; `decompress_piz` scans the packed bitmap window.
    #[allow(dead_code)]
    bitmap: Vec<u8>,
    lut: Vec<u16>,
    hcode: Vec<u64>,
    /// Packed 14-bit lookup entries: `0` = empty; bit 63 clear = `[SPECIAL_BIT |] (len << 32) | lit`
    /// (bit 62 flags `i_m` or `sym > u16::MAX`); bit 63 set = `LONG_BIT | (count << 32) | start`.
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

/// Populates `lut[..=max_val as usize]` in ascending order with `0` plus every set bit index in
/// `slice` (bytes `min_nz..min_nz + slice.len()` of the 8 KiB `PIZ` bitmap) and returns `max_val`.
///
/// Entries above `max_val` are left untouched; callers validate `sym <= max_val` before indexing.
pub(crate) fn reverse_lut_from_bitmap_window(min_nz: usize, slice: &[u8], lut: &mut [u16]) -> u16 {
    debug_assert!(min_nz.saturating_add(slice.len()) <= BITMAP_SIZE);
    debug_assert!(lut.len() >= LUT_SIZE);
    lut[0] = 0;
    let mut k = 1usize;
    let mut byte_idx = min_nz;
    let mut chunks = slice.chunks_exact(8);
    for chunk in &mut chunks {
        let mut word = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]) & !u64::from(byte_idx == 0);
        let base = (byte_idx << 3) as u16;
        while word != 0 {
            lut[k] = base + (word.trailing_zeros() as u16);
            k += 1;
            word &= word - 1;
        }
        byte_idx += 8;
    }
    for &byte in chunks.remainder() {
        let mut b = byte & !u8::from(byte_idx == 0);
        let base = (byte_idx << 3) as u16;
        while b != 0 {
            lut[k] = base | (b.trailing_zeros() as u16);
            k += 1;
            b &= b - 1;
        }
        byte_idx += 1;
    }
    (k - 1) as u16
}

/// Populates `lut[..=max_val as usize]` in ascending order with `0` plus every set bit index in
/// `bitmap` (little-endian bit order) and returns `max_val`.
pub(crate) fn reverse_lut_from_bitmap(bitmap: &[u8], lut: &mut [u16]) -> u16 {
    reverse_lut_from_bitmap_window(0, bitmap, lut)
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

pub(crate) fn huf_canonical_code_table(
    hcode: &mut [u64],
    im: usize,
    i_m: usize,
) -> Result<(), ExrError> {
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

pub(crate) fn huf_build_dec_table(
    hcode: &[u64],
    sym_range: (usize, usize),
    hdec: &mut [u64],
    long_counts: &mut [u32],
    long_syms: &mut Vec<LongCode>,
    base_bytes: usize,
    max_bytes: usize,
) -> Result<(), ExrError> {
    let (im, i_m) = sym_range;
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
    if total_long > long_syms.len() {
        long_syms.try_reserve_exact(total_long - long_syms.len()).map_err(|_| oom())?;
        long_syms.resize(total_long, LongCode::default());
    }
    let long_syms = &mut long_syms[..total_long];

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
            let special = if sym == i_m || sym > usize::from(u16::MAX) { SPECIAL_BIT } else { 0 };
            let packed = special | ((len as u64) << 32) | (sym as u64);
            let dst = &mut hdec[start..start + span];
            if dst.iter().any(|&slot| slot != 0) {
                return Err(ExrError::InvalidData);
            }
            dst.fill(packed);
        }
    }
    Ok(())
}

/// MSB-aligned 64-bit bitstream reader for OpenEXR `PIZ` Huffman payloads.
///
/// Maintains `lc <= 63` valid bits in the most-significant positions of `buf` with all remaining
/// `64 - lc` lower bits kept strictly zero so unmasked `buf >> shift` peeks match zero-padded EOF.
pub(crate) struct HufBitReader<'a> {
    data: &'a [u8],
    full_bytes: usize,
    rem_bits: u32,
    byte_pos: usize,
    buf: u64,
    lc: u32,
}

impl<'a> HufBitReader<'a> {
    #[inline]
    pub(crate) fn new(data: &'a [u8], n_bits: usize) -> Self {
        Self {
            data,
            full_bytes: n_bits >> 3,
            rem_bits: (n_bits & 7) as u32,
            byte_pos: 0,
            buf: 0,
            lc: 0,
        }
    }

    /// Refills the reservoir into `56..=63` valid bits whenever enough unread bits remain.
    #[inline(always)]
    pub(crate) fn refill(&mut self) {
        if self.lc >= 56 {
            return;
        }
        if self.full_bytes.saturating_sub(self.byte_pos) >= 8 {
            let s = &self.data[self.byte_pos..self.byte_pos + 8];
            let word = u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
            self.buf |= word >> self.lc;
            self.byte_pos += ((63 - self.lc) >> 3) as usize;
            self.lc |= 56;
            self.buf &= u64::MAX << (64 - self.lc);
        } else {
            self.refill_tail();
        }
    }

    #[cold]
    #[inline(never)]
    fn refill_tail(&mut self) {
        while self.lc <= 55 && self.byte_pos < self.full_bytes {
            let b = u64::from(self.data[self.byte_pos]);
            self.byte_pos += 1;
            self.buf |= b << (56 - self.lc);
            self.lc += 8;
        }
        if self.rem_bits != 0 && self.byte_pos == self.full_bytes && self.lc + self.rem_bits <= 63 {
            let top = u64::from(self.data[self.byte_pos] >> (8 - self.rem_bits));
            self.byte_pos += 1;
            self.buf |= top << (64 - self.lc - self.rem_bits);
            self.lc += self.rem_bits;
        }
    }

    #[inline(always)]
    pub(crate) fn consume(&mut self, n: u32) {
        debug_assert!(n > 0 && n < 64 && n <= self.lc);
        self.buf <<= n;
        self.lc -= n;
    }

    #[cfg(test)]
    pub(crate) fn bits_buf(&self) -> u64 {
        self.buf
    }

    #[cfg(test)]
    pub(crate) fn bit_count(&self) -> u32 {
        self.lc
    }

    #[cfg(test)]
    pub(crate) fn byte_offset(&self) -> usize {
        self.byte_pos
    }
}

#[cold]
#[inline(never)]
fn decode_long_symbol(
    reader: &mut HufBitReader<'_>,
    entry: u64,
    long_syms: &[LongCode],
) -> Result<u32, ExrError> {
    let prefix_bits = HUF_DECBITS as u32;
    if reader.lc < prefix_bits {
        return Err(ExrError::InvalidData);
    }
    // Every symbol in this bucket has length in 15..=58 and shares the already-matched 14-bit
    // prefix; dropping it and refilling guarantees at least 56 >= 44 trailing bits (or EOF).
    reader.consume(prefix_bits);
    reader.refill();
    let start = entry as u32 as usize;
    let count = ((entry >> 32) & 0x7FFF_FFFF) as usize;
    for cand in &long_syms[start..start + count] {
        let tail_len = u32::from(cand.len) - prefix_bits;
        if tail_len <= reader.lc {
            let tail_mask = (1u64 << tail_len) - 1;
            if (reader.buf >> (64 - tail_len)) == (cand.code & tail_mask) {
                reader.consume(tail_len);
                return Ok(cand.lit);
            }
        }
    }
    Err(ExrError::InvalidData)
}

pub(crate) fn huf_decode(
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
    let hdec: &[u64; HUF_DECSIZE] = hdec.try_into().map_err(|_| ExrError::InvalidData)?;
    let mut reader = HufBitReader::new(data, n_bits);
    let mut out_pos = 0usize;

    while out_pos < out.len() {
        if out.len().saturating_sub(out_pos) >= 4
            && reader.full_bytes.saturating_sub(reader.byte_pos) >= 8
        {
            let full_bytes = reader.full_bytes;
            let (mut byte_pos, mut buf, mut lc) = (reader.byte_pos, reader.buf, reader.lc);
            'fast: while out.len().saturating_sub(out_pos) >= 4
                && full_bytes.saturating_sub(byte_pos) >= 8
            {
                if lc < 56 {
                    let s = &data[byte_pos..byte_pos + 8];
                    let word =
                        u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
                    buf |= word >> lc;
                    byte_pos += ((63 - lc) >> 3) as usize;
                    lc |= 56;
                    buf &= u64::MAX << (64 - lc);
                }
                for slot in &mut out[out_pos..out_pos + 4] {
                    let entry = hdec[(buf >> (64 - HUF_DECBITS)) as usize];
                    let lit = entry as u32;
                    let len = ((entry >> 32) & 0xFF) as u32;
                    // Also catches entry == 0 (len == 0 wraps past HUF_DECBITS) and len > 14.
                    if (entry & FAST_SKIP_MASK) != 0
                        || lit == rlc
                        || len.wrapping_sub(1) >= HUF_DECBITS as u32
                    {
                        break 'fast;
                    }
                    *slot = lit as u16;
                    buf <<= len;
                    lc -= len;
                    out_pos += 1;
                }
            }
            (reader.byte_pos, reader.buf, reader.lc) = (byte_pos, buf, lc);
            if out_pos == out.len() {
                break;
            }
        }
        if reader.lc < (HUF_DECBITS as u32) + 8 {
            reader.refill();
        }
        if reader.lc == 0 {
            return Err(ExrError::UnexpectedEof);
        }
        let idx = (reader.buf >> (64 - HUF_DECBITS)) as usize;
        let entry = hdec[idx];
        if entry == 0 {
            return Err(ExrError::InvalidData);
        }

        let lit = if (entry & LONG_BIT) == 0 {
            let len = ((entry >> 32) & 0xFF) as u32;
            if len > reader.lc {
                return Err(ExrError::UnexpectedEof);
            }
            reader.consume(len);
            entry as u32
        } else {
            decode_long_symbol(&mut reader, entry, long_syms)?
        };

        if lit == rlc {
            if reader.lc < 8 {
                reader.refill();
            }
            if reader.lc < 8 || out_pos == 0 {
                return Err(ExrError::InvalidData);
            }
            let repeat = (reader.buf >> 56) as usize;
            reader.consume(8);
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
    if reader.lc != 0 || reader.byte_pos != reader.data.len() {
        return Err(ExrError::TrailingData);
    }

    Ok(())
}

#[inline(always)]
fn wdec14(l: u16, h: u16) -> (u16, u16) {
    let ls = i32::from(l as i16);
    let hi = i32::from(h as i16);
    let ai = ls + (hi & 1) + (hi >> 1);
    (ai as u16, (ai - hi) as u16)
}

#[inline(always)]
fn wdec16(l: u16, h: u16) -> (u16, u16) {
    let m = i32::from(l);
    let d = i32::from(h);
    let bb = (m - (d >> 1)) & 0xFFFF;
    let aa = (d + bb - 0x8000) & 0xFFFF;
    (aa as u16, bb as u16)
}

pub(crate) fn wav2_decode(
    buf: &mut [u16],
    base: usize,
    nx: usize,
    ox: usize,
    ny: usize,
    oy: usize,
    max_val: u16,
) {
    if max_val < (1 << 14) {
        wav2_decode_impl::<true>(buf, base, nx, ox, ny, oy);
    } else {
        wav2_decode_impl::<false>(buf, base, nx, ox, ny, oy);
    }
}

#[inline(always)]
fn wdec<const USE_14: bool>(l: u16, h: u16) -> (u16, u16) {
    if USE_14 { wdec14(l, h) } else { wdec16(l, h) }
}

#[inline(always)]
fn wdec4<const USE_14: bool>(v00: u16, v10: u16, v01: u16, v11: u16) -> (u16, u16, u16, u16) {
    let (t00, t01) = wdec::<USE_14>(v00, v01);
    let (t10, t11) = wdec::<USE_14>(v10, v11);
    let (r00, r10) = wdec::<USE_14>(t00, t10);
    let (r01, r11) = wdec::<USE_14>(t01, t11);
    (r00, r10, r01, r11)
}

fn wav2_decode_impl<const USE_14: bool>(
    buf: &mut [u16],
    base: usize,
    nx: usize,
    ox: usize,
    ny: usize,
    oy: usize,
) {
    let n = nx.min(ny);
    if n == 0 {
        return;
    }
    let mut p = 1usize;
    while p <= n {
        let Some(next) = p.checked_shl(1) else { break };
        p = next;
    }
    let mut p2 = p >> 1;
    p = p2 >> 1;

    while p >= 1 {
        let (p_oy, p_ox, p2_ox) = (p * oy, p * ox, p2 * ox);
        let mut py = 0usize;
        while py + p2 <= ny {
            let row0 = base + py * oy;
            let row1 = row0 + p_oy;
            if ox == 1 && p_oy >= nx && buf.len().saturating_sub(row1) >= nx {
                let (top, bot) = buf[row0..row1 + nx].split_at_mut(p_oy);
                let top = &mut top[..nx];
                let mut px = 0usize;
                while px + p2 <= nx {
                    (top[px], top[px + p], bot[px], bot[px + p]) =
                        wdec4::<USE_14>(top[px], top[px + p], bot[px], bot[px + p]);
                    px += p2;
                }
                if (nx & p) != 0 {
                    (top[px], bot[px]) = wdec::<USE_14>(top[px], bot[px]);
                }
            } else {
                let (mut px, mut x_off) = (0usize, 0usize);
                while px + p2 <= nx {
                    let (i00, i01) = (row0 + x_off, row1 + x_off);
                    (buf[i00], buf[i00 + p_ox], buf[i01], buf[i01 + p_ox]) =
                        wdec4::<USE_14>(buf[i00], buf[i00 + p_ox], buf[i01], buf[i01 + p_ox]);
                    x_off += p2_ox;
                    px += p2;
                }
                if (nx & p) != 0 {
                    (buf[row0 + x_off], buf[row1 + x_off]) =
                        wdec::<USE_14>(buf[row0 + x_off], buf[row1 + x_off]);
                }
            }
            py += p2;
        }
        if (ny & p) != 0 {
            let row0 = base + py * oy;
            let (mut px, mut x_off) = (0usize, 0usize);
            while px + p2 <= nx {
                let i00 = row0 + x_off;
                (buf[i00], buf[i00 + p_ox]) = wdec::<USE_14>(buf[i00], buf[i00 + p_ox]);
                x_off += p2_ox;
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
    let max_val = if let Some(slice) = bitmap_slice {
        if min_nz == 0 {
            reverse_lut_from_bitmap(slice, &mut tables.lut)
        } else {
            reverse_lut_from_bitmap_window(min_nz, slice, &mut tables.lut)
        }
    } else {
        tables.lut[0] = 0;
        0
    };

    if total_u16 > samples.len() {
        samples.try_reserve_exact(total_u16 - samples.len()).map_err(|_| oom())?;
        samples.resize(total_u16, 0u16);
    }
    let samples = &mut samples[..total_u16];

    huf_unpack_enc_table(table_bytes, im, i_m, &mut tables.hcode)?;
    huf_canonical_code_table(&mut tables.hcode, im, i_m)?;
    huf_build_dec_table(
        &tables.hcode,
        (im, i_m),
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

    let lut = &tables.lut[..=usize::from(max_val)];
    let mut dst_pos = 0usize;
    for y in 0..lines_in_chunk {
        let mut base = 0usize;
        for ch in channels {
            let row_u16 = width * ch.pixel_type.u16_count();
            let src = &samples[base + y * row_u16..base + (y + 1) * row_u16];
            let dst = &mut out[dst_pos..dst_pos + row_u16 * 2];
            for (&sym, pair) in src.iter().zip(dst.chunks_exact_mut(2)) {
                let &mapped = lut.get(usize::from(sym)).ok_or(ExrError::InvalidData)?;
                let le = mapped.to_le_bytes();
                pair[0] = le[0];
                pair[1] = le[1];
            }
            dst_pos += row_u16 * 2;
            base += row_u16 * lines_in_chunk;
        }
    }
    Ok(())
}
