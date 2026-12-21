//! Pure-Rust BC7 (BPTC) software block decoder (Khronos Data Format Specification §17).

const WEIGHTS_2: [u16; 4] = [0, 21, 43, 64];
const WEIGHTS_3: [u16; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
const WEIGHTS_4: [u16; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

/// 2-subset partition bitmasks (1 bit per texel `i in 0..16`: `(mask >> i) & 1`).
static PARTITION_2: [u16; 64] = [
    0xCCCC, 0x8888, 0xEEEE, 0xECC8, 0xC880, 0xFEEC, 0xFEC8, 0xEC80,
    0xC800, 0xFFEC, 0xFE80, 0xE800, 0xFFE8, 0xFF00, 0xFFF0, 0xF000,
    0xF710, 0x008E, 0x7100, 0x08CE, 0x008C, 0x7310, 0x3100, 0x8CCE,
    0x088C, 0x3110, 0x6666, 0x366C, 0x17E8, 0x0FF0, 0x718E, 0x399C,
    0xAAAA, 0xF0F0, 0x5A5A, 0x33CC, 0x3C3C, 0x55AA, 0x9696, 0xA55A,
    0x73CE, 0x13C8, 0x324C, 0x3BDC, 0x6996, 0xC33C, 0x9966, 0x0660,
    0x0272, 0x04E4, 0x4E40, 0x2720, 0xC936, 0x936C, 0x39C6, 0x639C,
    0x9336, 0x9CC6, 0x817E, 0xE718, 0xCCF0, 0x0FCC, 0x7744, 0xEE22,
];

/// 3-subset partition tables (2 bits per texel `i in 0..16`: `(word >> (2 * i)) & 3`).
static PARTITION_3: [u32; 64] = [
    0xAA68_5050, 0x6A5A_5040, 0x5A5A_4200, 0x5450_A0A8,
    0xA5A5_0000, 0xA0A0_5050, 0x5555_A0A0, 0x5A5A_5050,
    0xAA55_0000, 0xAA55_5500, 0xAAAA_5500, 0x9090_9090,
    0x9494_9494, 0xA4A4_A4A4, 0xA9A5_9450, 0x2A0A_4250,
    0xA594_5040, 0x0A42_5054, 0xA5A5_A500, 0x55A0_A0A0,
    0xA8A8_5454, 0x6A6A_4040, 0xA4A4_5000, 0x1A1A_0500,
    0x0050_A4A4, 0xAAA5_9090, 0x1469_6914, 0x6969_1400,
    0xA085_85A0, 0xAA82_1414, 0x50A4_A450, 0x6A5A_0200,
    0xA9A5_8000, 0x5090_A0A8, 0xA8A0_9050, 0x2424_2424,
    0x00AA_5500, 0x2492_4924, 0x2449_9224, 0x50A5_0A50,
    0x500A_A550, 0xAAAA_4444, 0x6666_0000, 0xA5A0_A5A0,
    0x50A0_50A0, 0x6928_6928, 0x44AA_AA44, 0x6666_6600,
    0xAA44_4444, 0x54A8_54A8, 0x9580_9580, 0x9696_9600,
    0xA854_54A8, 0x8095_9580, 0xAA14_1414, 0x9696_0000,
    0xAAAA_1414, 0xA050_50A0, 0xA0A5_A5A0, 0x9600_0000,
    0x4080_4080, 0xA9A8_A9A8, 0xAAAA_AA44, 0x2A4A_5254,
];

/// Second-subset anchor index for 2-subset partitions (Khronos BC7 spec Table 155).
const ANCHOR_2: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15,
    15,  2,  8,  2,  2,  8,  8, 15,  2,  8,  2,  2,  8,  8,  2,  2,
    15, 15,  6,  8,  2,  8, 15, 15,  2,  8,  2,  2,  2, 15, 15,  6,
     6,  2,  6,  8, 15, 15,  2,  2, 15, 15, 15, 15, 15,  2,  2, 15,
];

/// Subset-1 anchor index for 3-subset partitions (Khronos BC7 spec Table 156).
const ANCHOR_3A: [u8; 64] = [
     3,  3, 15, 15,  8,  3, 15, 15,  8,  8,  6,  6,  6,  5,  3,  3,
     3,  3,  8, 15,  3,  3,  6, 10,  5,  8,  8,  6,  8,  5, 15, 15,
     8, 15,  3,  5,  6, 10,  8, 15, 15,  3, 15,  5, 15, 15, 15, 15,
     3, 15,  5,  5,  5,  8,  5, 10,  5, 10,  8, 13, 15, 12,  3,  3,
];

/// Subset-2 anchor index for 3-subset partitions (Khronos BC7 spec Table 157).
const ANCHOR_3B: [u8; 64] = [
    15,  8,  8,  3, 15, 15,  3,  8, 15, 15, 15, 15, 15, 15, 15,  8,
    15,  8, 15,  3, 15,  8, 15,  8,  3, 15,  6, 10, 15, 15, 10,  8,
    15,  3, 15, 10, 10,  8,  9, 10,  6, 15,  8, 15,  3,  6,  6,  8,
    15,  3, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15,  3, 15, 15,  8,
];

struct BitReader {
    lo: u64,
    hi: u64,
    pos: u32,
}

impl BitReader {
    #[inline]
    fn new(block: &[u8; 16]) -> Self {
        Self {
            lo: u64::from_le_bytes(block[0..8].try_into().unwrap()),
            hi: u64::from_le_bytes(block[8..16].try_into().unwrap()),
            pos: 0,
        }
    }

    #[inline]
    fn read(&mut self, bits: u32) -> u32 {
        if bits == 0 {
            return 0;
        }
        let p = self.pos;
        self.pos = p + bits;
        let mask = (1u64 << bits) - 1;
        let val = if p + bits <= 64 {
            (self.lo >> p) & mask
        } else if p >= 64 {
            (self.hi >> (p - 64)) & mask
        } else {
            let lo_part = self.lo >> p;
            let hi_part = self.hi << (64 - p);
            (lo_part | hi_part) & mask
        };
        val as u32
    }
}

#[derive(Clone, Copy)]
struct ModeInfo {
    ns: usize,
    pb: u32,
    rb: u32,
    isb: u32,
    cb: u32,
    ab: u32,
    epb: bool,
    spb: bool,
    ib: u32,
    ib2: u32,
}

static MODES: [ModeInfo; 8] = [
    ModeInfo { ns: 3, pb: 4, rb: 0, isb: 0, cb: 4, ab: 0, epb: true,  spb: false, ib: 3, ib2: 0 },
    ModeInfo { ns: 2, pb: 6, rb: 0, isb: 0, cb: 6, ab: 0, epb: false, spb: true,  ib: 3, ib2: 0 },
    ModeInfo { ns: 3, pb: 6, rb: 0, isb: 0, cb: 5, ab: 0, epb: false, spb: false, ib: 2, ib2: 0 },
    ModeInfo { ns: 2, pb: 6, rb: 0, isb: 0, cb: 7, ab: 0, epb: true,  spb: false, ib: 2, ib2: 0 },
    ModeInfo { ns: 1, pb: 0, rb: 2, isb: 1, cb: 5, ab: 6, epb: false, spb: false, ib: 2, ib2: 3 },
    ModeInfo { ns: 1, pb: 0, rb: 2, isb: 0, cb: 7, ab: 8, epb: false, spb: false, ib: 2, ib2: 2 },
    ModeInfo { ns: 1, pb: 0, rb: 0, isb: 0, cb: 7, ab: 7, epb: true,  spb: false, ib: 4, ib2: 0 },
    ModeInfo { ns: 2, pb: 6, rb: 0, isb: 0, cb: 5, ab: 5, epb: true,  spb: false, ib: 2, ib2: 0 },
];

#[inline]
fn unquantize_channel(val: u32, bits: u32) -> u8 {
    let shift = 8 - bits;
    ((val << shift) | (val >> (bits - shift))) as u8
}

#[inline]
fn interp(e0: u8, e1: u8, w: u16) -> u8 {
    (((64 - w) * u16::from(e0) + w * u16::from(e1) + 32) >> 6) as u8
}

#[inline]
fn weight_for(bits: u32, idx: u32) -> u16 {
    match bits {
        2 => WEIGHTS_2[idx as usize & 3],
        3 => WEIGHTS_3[idx as usize & 7],
        _ => WEIGHTS_4[idx as usize & 15],
    }
}

#[inline]
fn subset_of(ns: usize, partition: usize, texel: usize) -> usize {
    match ns {
        1 => 0,
        2 => ((PARTITION_2[partition] >> texel) & 1) as usize,
        _ => ((PARTITION_3[partition] >> (texel * 2)) & 3) as usize,
    }
}

#[inline]
fn is_anchor(ns: usize, partition: usize, texel: usize) -> bool {
    if texel == 0 {
        return true;
    }
    match ns {
        2 => texel == ANCHOR_2[partition] as usize,
        3 => texel == ANCHOR_3A[partition] as usize || texel == ANCHOR_3B[partition] as usize,
        _ => false,
    }
}

/// Decodes one 16-byte BC7 block into 16 row-major RGBA8 texels.
pub(crate) fn decode_block(block: &[u8; 16]) -> [[u8; 4]; 16] {
    let first = block[0];
    if first == 0 {
        return [[0, 0, 0, 0]; 16];
    }
    let mode_idx = first.trailing_zeros() as usize;
    let m = MODES[mode_idx];
    let mut br = BitReader::new(block);
    br.pos = (mode_idx + 1) as u32;

    let partition = br.read(m.pb) as usize;
    let rotation = br.read(m.rb);
    let idx_sel = br.read(m.isb);

    let ep_count = m.ns * 2;
    let mut ep = [[0u32; 4]; 6];
    for ch in 0..3 {
        for e in &mut ep[..ep_count] {
            e[ch] = br.read(m.cb);
        }
    }
    if m.ab > 0 {
        for e in &mut ep[..ep_count] {
            e[3] = br.read(m.ab);
        }
    }
    let mut cb_total = m.cb;
    let mut ab_total = m.ab;
    if m.epb {
        cb_total += 1;
        if m.ab > 0 {
            ab_total += 1;
        }
        for e in &mut ep[..ep_count] {
            let p = br.read(1);
            e[0] = (e[0] << 1) | p;
            e[1] = (e[1] << 1) | p;
            e[2] = (e[2] << 1) | p;
            if m.ab > 0 {
                e[3] = (e[3] << 1) | p;
            }
        }
    } else if m.spb {
        cb_total += 1;
        for s in 0..m.ns {
            let p = br.read(1);
            for k in 0..2 {
                let e = &mut ep[s * 2 + k];
                e[0] = (e[0] << 1) | p;
                e[1] = (e[1] << 1) | p;
                e[2] = (e[2] << 1) | p;
            }
        }
    }

    let mut ep8 = [[255u8; 4]; 6];
    for i in 0..ep_count {
        ep8[i][0] = unquantize_channel(ep[i][0], cb_total);
        ep8[i][1] = unquantize_channel(ep[i][1], cb_total);
        ep8[i][2] = unquantize_channel(ep[i][2], cb_total);
        ep8[i][3] = if ab_total > 0 { unquantize_channel(ep[i][3], ab_total) } else { 255 };
    }

    let mut idx1 = [0u32; 16];
    for (i, slot) in idx1.iter_mut().enumerate() {
        let bits = if is_anchor(m.ns, partition, i) { m.ib - 1 } else { m.ib };
        *slot = br.read(bits);
    }
    let mut idx2 = [0u32; 16];
    if m.ib2 > 0 {
        for (i, slot) in idx2.iter_mut().enumerate() {
            let bits = if i == 0 { m.ib2 - 1 } else { m.ib2 };
            *slot = br.read(bits);
        }
    }

    let mut out = [[0u8; 4]; 16];
    for i in 0..16 {
        let s = subset_of(m.ns, partition, i);
        let e0 = ep8[s * 2];
        let e1 = ep8[s * 2 + 1];
        let (cw, aw) = if m.ib2 == 0 {
            let w = weight_for(m.ib, idx1[i]);
            (w, w)
        } else if idx_sel == 0 {
            (weight_for(m.ib, idx1[i]), weight_for(m.ib2, idx2[i]))
        } else {
            (weight_for(m.ib2, idx2[i]), weight_for(m.ib, idx1[i]))
        };
        let mut px = [
            interp(e0[0], e1[0], cw),
            interp(e0[1], e1[1], cw),
            interp(e0[2], e1[2], cw),
            interp(e0[3], e1[3], aw),
        ];
        match rotation {
            1 => px.swap(0, 3),
            2 => px.swap(1, 3),
            3 => px.swap(2, 3),
            _ => {}
        }
        out[i] = px;
    }
    out
}

/// Decodes a tightly packed row-major BC7 mip level of size `width × height` into RGBA8 bytes,
/// enforcing `max_alloc` before allocating the output buffer.
pub(crate) fn decode_image(
    width: u32,
    height: u32,
    blocks: &[u8],
    max_alloc: u64,
) -> Result<Vec<u8>, crate::ImageError> {
    let out_len = crate::blocks::checked_rgba_bytes(width, height, max_alloc)?;
    let (w, h) = (width as usize, height as usize);
    let (bx, by) = (w.div_ceil(4), h.div_ceil(4));
    let oom = |_| crate::ImageError("image exceeds pixel budget".into());
    let mut out = Vec::new();
    out.try_reserve_exact(out_len).map_err(oom)?;
    let strip_len = h.min(4) * w * 4;
    let mut strip = Vec::new();
    strip.try_reserve_exact(strip_len).map_err(oom)?;
    strip.resize(strip_len, 0);
    for ty in 0..by {
        let rows_here = (h - ty * 4).min(4);
        for tx in 0..bx {
            let off = (ty * bx + tx) * 16;
            let decoded = blocks
                .get(off..off + 16)
                .and_then(|c| <&[u8; 16]>::try_from(c).ok())
                .map_or([[0; 4]; 16], decode_block);
            let cols_here = (w - tx * 4).min(4);
            for py in 0..rows_here {
                let dst = (py * w + tx * 4) * 4;
                for px in 0..cols_here {
                    strip[dst + px * 4..dst + px * 4 + 4].copy_from_slice(&decoded[py * 4 + px]);
                }
            }
        }
        out.extend_from_slice(&strip[..rows_here * w * 4]);
    }
    debug_assert_eq!(out.len(), out_len);
    Ok(out)
}

#[cfg(test)]
pub(crate) fn verify_tables_consistent() {
    for p in 0..64 {
        assert_eq!(subset_of(2, p, ANCHOR_2[p] as usize), 1, "2-subset anchor {p}");
        assert_eq!(subset_of(3, p, ANCHOR_3A[p] as usize), 1, "3-subset anchor A {p}");
        assert_eq!(subset_of(3, p, ANCHOR_3B[p] as usize), 2, "3-subset anchor B {p}");
    }
}