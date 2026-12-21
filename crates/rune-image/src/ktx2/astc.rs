//! Pure-Rust ASTC 2D LDR software block decoder (Khronos ASTC Data Format Specification).

const ERROR_COLOR: [u8; 4] = [255, 0, 255, 255];

/// BISE range descriptor: `(trits, quints, bits)`.
const BISE_RANGES: [(u8, u8, u8); 21] = [
    (0, 0, 1), // 0: 0..1
    (1, 0, 0), // 1: 0..2
    (0, 0, 2), // 2: 0..3
    (0, 1, 0), // 3: 0..4
    (1, 0, 1), // 4: 0..5
    (0, 0, 3), // 5: 0..7
    (0, 1, 1), // 6: 0..9
    (1, 0, 2), // 7: 0..11
    (0, 0, 4), // 8: 0..15
    (0, 1, 2), // 9: 0..19
    (1, 0, 3), // 10: 0..23
    (0, 0, 5), // 11: 0..31
    (0, 1, 3), // 12: 0..39
    (1, 0, 4), // 13: 0..47
    (0, 0, 6), // 14: 0..63
    (0, 1, 4), // 15: 0..79
    (1, 0, 5), // 16: 0..95
    (0, 0, 7), // 17: 0..127
    (0, 1, 5), // 18: 0..159
    (1, 0, 6), // 19: 0..191
    (0, 0, 8), // 20: 0..255
];

#[inline]
fn get_bits(lo: u64, hi: u64, start: u32, len: u32) -> u32 {
    if len == 0 {
        return 0;
    }
    let mask = if len >= 32 { u32::MAX as u64 } else { (1u64 << len) - 1 };
    let val = if start + len <= 64 {
        (lo >> start) & mask
    } else if start >= 64 {
        (hi >> (start - 64)) & mask
    } else {
        ((lo >> start) | (hi << (64 - start))) & mask
    };
    val as u32
}

#[inline]
fn reverse_128(lo: u64, hi: u64) -> (u64, u64) {
    (hi.reverse_bits(), lo.reverse_bits())
}

#[inline]
fn bise_bit_count(count: usize, range_idx: usize) -> usize {
    let (t, q, b) = BISE_RANGES[range_idx];
    let t_bits = if t != 0 { (count * 8).div_ceil(5) } else { 0 };
    let q_bits = if q != 0 { (count * 7).div_ceil(3) } else { 0 };
    t_bits + q_bits + count * (b as usize)
}

#[inline]
fn decode_trit_block(t: u32) -> [u8; 5] {
    let (c, t4, t3) = if ((t >> 2) & 7) == 7 {
        ((((t >> 5) & 7) << 2) | (t & 3), 2u8, 2u8)
    } else {
        let c = t & 0x1F;
        if ((t >> 5) & 3) == 3 {
            (c, 2u8, ((t >> 7) & 1) as u8)
        } else {
            (c, ((t >> 7) & 1) as u8, ((t >> 5) & 3) as u8)
        }
    };
    let (t2, t1, t0) = if (c & 3) == 3 {
        let b3 = (c >> 3) & 1;
        let b2 = (c >> 2) & 1;
        (2u8, ((c >> 4) & 1) as u8, ((b3 << 1) | (b2 & (b3 ^ 1))) as u8)
    } else if ((c >> 2) & 3) == 3 {
        (2u8, 2u8, (c & 3) as u8)
    } else {
        (((c >> 4) & 1) as u8, ((c >> 2) & 3) as u8, (c & 3) as u8)
    };
    [t0, t1, t2, t3, t4]
}

#[inline]
fn decode_quint_block(q: u32) -> [u8; 3] {
    if ((q >> 1) & 3) == 3 && ((q >> 5) & 3) == 0 {
        let b0 = q & 1;
        let m2 = (b0 << 2) | ((((q >> 4) & 1) & (b0 ^ 1)) << 1) | (((q >> 3) & 1) & (b0 ^ 1));
        return [4, 4, m2 as u8];
    }
    let (m2, c) = if ((q >> 1) & 3) == 3 {
        (4u8, (((q >> 3) & 3) << 3) | ((!(q >> 5) & 3) << 1) | (q & 1))
    } else {
        (((q >> 5) & 3) as u8, q & 0x1F)
    };
    let (m1, m0) = if (c & 7) == 5 {
        (4u8, ((c >> 3) & 3) as u8)
    } else {
        (((c >> 3) & 3) as u8, (c & 7) as u8)
    };
    [m0, m1, m2]
}

/// Decodes `count` BISE integers in `range_idx` starting at `start_bit` into `out[..count]`.
fn decode_bise(lo: u64, hi: u64, start_bit: u32, count: usize, range_idx: usize, out: &mut [u8]) {
    let (t, q, b) = BISE_RANGES[range_idx];
    let bits = u32::from(b);
    let mut pos = start_bit;
    if t != 0 {
        let mut i = 0;
        while i < count {
            let rem = count - i;
            let mut low = [0u8; 5];
            let mut tb = 0u32;
            low[0] = get_bits(lo, hi, pos, bits) as u8;
            pos += bits;
            tb |= get_bits(lo, hi, pos, 2);
            pos += 2;
            if rem > 1 {
                low[1] = get_bits(lo, hi, pos, bits) as u8;
                pos += bits;
                tb |= get_bits(lo, hi, pos, 2) << 2;
                pos += 2;
            }
            if rem > 2 {
                low[2] = get_bits(lo, hi, pos, bits) as u8;
                pos += bits;
                tb |= get_bits(lo, hi, pos, 1) << 4;
                pos += 1;
            }
            if rem > 3 {
                low[3] = get_bits(lo, hi, pos, bits) as u8;
                pos += bits;
                tb |= get_bits(lo, hi, pos, 2) << 5;
                pos += 2;
            }
            if rem > 4 {
                low[4] = get_bits(lo, hi, pos, bits) as u8;
                pos += bits;
                tb |= get_bits(lo, hi, pos, 1) << 7;
                pos += 1;
            }
            let trits = decode_trit_block(tb);
            for k in 0..rem.min(5) {
                out[i + k] = (trits[k] << b) | low[k];
            }
            i += 5;
        }
    } else if q != 0 {
        let mut i = 0;
        while i < count {
            let rem = count - i;
            let mut low = [0u8; 3];
            let mut qb = 0u32;
            low[0] = get_bits(lo, hi, pos, bits) as u8;
            pos += bits;
            qb |= get_bits(lo, hi, pos, 3);
            pos += 3;
            if rem > 1 {
                low[1] = get_bits(lo, hi, pos, bits) as u8;
                pos += bits;
                qb |= get_bits(lo, hi, pos, 2) << 3;
                pos += 2;
            }
            if rem > 2 {
                low[2] = get_bits(lo, hi, pos, bits) as u8;
                pos += bits;
                qb |= get_bits(lo, hi, pos, 2) << 5;
                pos += 2;
            }
            let quints = decode_quint_block(qb);
            for k in 0..rem.min(3) {
                out[i + k] = (quints[k] << b) | low[k];
            }
            i += 3;
        }
    } else {
        for slot in out.iter_mut().take(count) {
            *slot = get_bits(lo, hi, pos, bits) as u8;
            pos += bits;
        }
    }
}

#[inline]
fn bit(v: u32, i: u32) -> u32 {
    (v >> i) & 1
}

#[inline]
fn unquantize_weight(range_idx: usize, val: u8) -> u8 {
    let v = u32::from(val);
    let u = match range_idx {
        0 => return if v != 0 { 64 } else { 0 },
        1 => return (v * 32) as u8,
        2 => v * 21,
        3 => return (v * 16) as u8,
        4 => {
            let a = if (v & 1) != 0 { 0x7F } else { 0 };
            let t = ((v >> 1) * 50) ^ a;
            (a & 0x20) | (t >> 2)
        }
        5 => (v << 3) | v,
        6 => {
            let a = if (v & 1) != 0 { 0x7F } else { 0 };
            let t = ((v >> 1) * 28) ^ a;
            (a & 0x20) | (t >> 2)
        }
        7 => {
            let a = if (v & 1) != 0 { 0x7F } else { 0 };
            let b1 = bit(v, 1);
            let b = (b1 << 6) | (b1 << 2) | b1;
            let t = ((v >> 2) * 23 + b) ^ a;
            (a & 0x20) | (t >> 2)
        }
        8 => (v << 2) | (v >> 2),
        9 => {
            let a = if (v & 1) != 0 { 0x7F } else { 0 };
            let b1 = bit(v, 1);
            let b = (b1 << 6) | (b1 << 1);
            let t = ((v >> 2) * 13 + b) ^ a;
            (a & 0x20) | (t >> 2)
        }
        10 => {
            let a = if (v & 1) != 0 { 0x7F } else { 0 };
            let b1 = bit(v, 1);
            let b2 = bit(v, 2);
            let b = (b2 << 6) | (b1 << 5) | (b2 << 1) | b1;
            let t = ((v >> 3) * 11 + b) ^ a;
            (a & 0x20) | (t >> 2)
        }
        _ => (v << 1) | (v >> 4),
    };
    (if u > 32 { u + 1 } else { u }) as u8
}

#[inline]
fn unquantize_color(range_idx: usize, val: u8) -> u8 {
    let v = u32::from(val);
    match range_idx {
        5 => return ((v << 5) | (v << 2) | (v >> 1)) as u8,
        8 => return ((v << 4) | v) as u8,
        11 => return ((v << 3) | (v >> 2)) as u8,
        14 => return ((v << 2) | (v >> 4)) as u8,
        17 => return ((v << 1) | (v >> 6)) as u8,
        20 => return v as u8,
        _ => {}
    }
    let a = if (v & 1) != 0 { 0x1FF } else { 0 };
    let (b, c, d) = match range_idx {
        4 => (0, 204, v >> 1),
        6 => (0, 113, v >> 1),
        7 => {
            let b1 = bit(v, 1);
            ((b1 << 8) | (b1 << 4) | (b1 << 2) | (b1 << 1), 93, v >> 2)
        }
        9 => {
            let b1 = bit(v, 1);
            ((b1 << 8) | (b1 << 3) | (b1 << 2), 54, v >> 2)
        }
        10 => {
            let (b1, b2) = (bit(v, 1), bit(v, 2));
            ((b2 << 8) | (b1 << 7) | (b2 << 3) | (b1 << 2) | (b2 << 1) | b1, 44, v >> 3)
        }
        12 => {
            let (b1, b2) = (bit(v, 1), bit(v, 2));
            ((b2 << 8) | (b1 << 7) | (b2 << 2) | (b1 << 1) | b2, 26, v >> 3)
        }
        13 => {
            let (b1, b2, b3) = (bit(v, 1), bit(v, 2), bit(v, 3));
            ((b3 << 8) | (b2 << 7) | (b1 << 6) | (b3 << 2) | (b2 << 1) | b1, 22, v >> 4)
        }
        15 => {
            let (b1, b2, b3) = (bit(v, 1), bit(v, 2), bit(v, 3));
            ((b3 << 8) | (b2 << 7) | (b1 << 6) | (b3 << 1) | b2, 13, v >> 4)
        }
        16 => {
            let (b1, b2, b3, b4) = (bit(v, 1), bit(v, 2), bit(v, 3), bit(v, 4));
            ((b4 << 8) | (b3 << 7) | (b2 << 6) | (b1 << 5) | (b4 << 1) | b3, 11, v >> 5)
        }
        18 => {
            let (b1, b2, b3, b4) = (bit(v, 1), bit(v, 2), bit(v, 3), bit(v, 4));
            ((b4 << 8) | (b3 << 7) | (b2 << 6) | (b1 << 5) | b4, 6, v >> 5)
        }
        _ => {
            let (b1, b2, b3, b4, b5) = (bit(v, 1), bit(v, 2), bit(v, 3), bit(v, 4), bit(v, 5));
            ((b5 << 8) | (b4 << 7) | (b3 << 6) | (b2 << 5) | (b1 << 4) | b5, 5, v >> 6)
        }
    };
    let t = (d * c + b) ^ a;
    ((a & 0x80) | (t >> 2)) as u8
}

struct BlockMode {
    grid_w: usize,
    grid_h: usize,
    weight_range: usize,
    dual_plane: bool,
}

fn decode_block_mode(m: u32) -> Option<BlockMode> {
    if (m & 0xF) == 0 {
        return None;
    }
    let a = ((m >> 5) & 3) as usize;
    let (grid_w, grid_h, r, h, dual_plane) = if (m & 3) == 0 {
        let r = (((m >> 2) & 3) << 1) | ((m >> 4) & 1);
        if r < 2 {
            return None;
        }
        let d = ((m >> 10) & 1) != 0;
        let h_bit = ((m >> 9) & 1) != 0;
        match (m >> 7) & 3 {
            0 => (12, a + 2, r, h_bit, d),
            1 => (a + 2, 12, r, h_bit, d),
            2 => {
                let b = ((m >> 9) & 3) as usize;
                (a + 6, b + 6, r, false, false)
            }
            _ => match (m >> 5) & 3 {
                0 => (6, 10, r, h_bit, d),
                1 => (10, 6, r, h_bit, d),
                _ => return None,
            },
        }
    } else {
        let r = ((m & 3) << 1) | ((m >> 4) & 1);
        let d = ((m >> 10) & 1) != 0;
        let h_bit = ((m >> 9) & 1) != 0;
        let b = ((m >> 7) & 3) as usize;
        match (m >> 2) & 3 {
            0 => (b + 4, a + 2, r, h_bit, d),
            1 => (b + 8, a + 2, r, h_bit, d),
            2 => (a + 2, b + 8, r, h_bit, d),
            _ => {
                let b7 = ((m >> 7) & 1) as usize;
                if ((m >> 8) & 1) == 0 {
                    (a + 2, b7 + 6, r, h_bit, d)
                } else {
                    (b7 + 2, a + 2, r, h_bit, d)
                }
            }
        }
    };
    let weight_range = (r - 2) as usize + if h { 6 } else { 0 };
    Some(BlockMode { grid_w, grid_h, weight_range, dual_plane })
}

#[inline]
fn hash52(mut p: u32) -> u32 {
    p ^= p >> 15;
    p = p.wrapping_sub(p << 17);
    p = p.wrapping_add(p << 7);
    p = p.wrapping_add(p << 4);
    p ^= p >> 5;
    p = p.wrapping_add(p << 16);
    p ^= p >> 7;
    p ^= p >> 3;
    p ^= p << 6;
    p ^= p >> 17;
    p
}

pub(super) fn select_partition(seed: u32, mut x: u32, mut y: u32, part_count: usize, small_block: bool) -> usize {
    if small_block {
        x <<= 1;
        y <<= 1;
    }
    let s = seed + 1024 * (part_count as u32 - 1);
    let rnum = hash52(s);
    let mut s1 = rnum & 0xF;
    let mut s2 = (rnum >> 4) & 0xF;
    let mut s3 = (rnum >> 8) & 0xF;
    let mut s4 = (rnum >> 12) & 0xF;
    let mut s5 = (rnum >> 16) & 0xF;
    let mut s6 = (rnum >> 20) & 0xF;
    let mut s7 = (rnum >> 24) & 0xF;
    let mut s8 = (rnum >> 28) & 0xF;

    s1 *= s1; s2 *= s2; s3 *= s3; s4 *= s4;
    s5 *= s5; s6 *= s6; s7 *= s7; s8 *= s8;

    let (sh1, sh2) = if (s & 1) != 0 {
        (if (s & 2) != 0 { 4 } else { 5 }, if part_count == 3 { 6 } else { 5 })
    } else {
        (if part_count == 3 { 6 } else { 5 }, if (s & 2) != 0 { 4 } else { 5 })
    };
    s1 >>= sh1; s2 >>= sh2; s3 >>= sh1; s4 >>= sh2;
    s5 >>= sh1; s6 >>= sh2; s7 >>= sh1; s8 >>= sh2;

    let a = (s1 * x + s2 * y + (rnum >> 14)) & 0x3F;
    let b = (s3 * x + s4 * y + (rnum >> 10)) & 0x3F;
    let c = if part_count >= 3 { (s5 * x + s6 * y + (rnum >> 6)) & 0x3F } else { 0 };
    let d = if part_count >= 4 { (s7 * x + s8 * y + (rnum >> 2)) & 0x3F } else { 0 };
    if a >= b && a >= c && a >= d { 0 }
    else if b >= c && b >= d { 1 }
    else if c >= d { 2 }
    else { 3 }
}

#[inline]
fn bit_transfer_signed(a: &mut i32, b: &mut i32) {
    *b >>= 1;
    *b |= *a & 0x80;
    *a >>= 1;
    *a &= 0x3F;
    if (*a & 0x20) != 0 {
        *a -= 0x40;
    }
}

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline]
fn blue_contract(r: i32, g: i32, b: i32, a: i32) -> [u8; 4] {
    [clamp_u8((r + b) >> 1), clamp_u8((g + b) >> 1), clamp_u8(b), clamp_u8(a)]
}

fn decode_endpoints(cem: u8, v: &[u8]) -> ([u8; 4], [u8; 4]) {
    let val = |i: usize| i32::from(*v.get(i).unwrap_or(&0));
    match cem {
        0 => {
            let (v0, v1) = (val(0) as u8, val(1) as u8);
            ([v0, v0, v0, 255], [v1, v1, v1, 255])
        }
        1 => {
            let l0 = (val(0) >> 2) | (val(1) & 0xC0);
            let l1 = (l0 + (val(1) & 0x3F)).min(255);
            ([l0 as u8, l0 as u8, l0 as u8, 255], [l1 as u8, l1 as u8, l1 as u8, 255])
        }
        4 => {
            let (v0, v1, v2, v3) = (val(0) as u8, val(1) as u8, val(2) as u8, val(3) as u8);
            ([v0, v0, v0, v2], [v1, v1, v1, v3])
        }
        5 => {
            let (mut v0, mut v1, mut v2, mut v3) = (val(0), val(1), val(2), val(3));
            bit_transfer_signed(&mut v1, &mut v0);
            bit_transfer_signed(&mut v3, &mut v2);
            let e0 = [clamp_u8(v0), clamp_u8(v0), clamp_u8(v0), clamp_u8(v2)];
            let e1 = [clamp_u8(v0 + v1), clamp_u8(v0 + v1), clamp_u8(v0 + v1), clamp_u8(v2 + v3)];
            (e0, e1)
        }
        6 => {
            let (v0, v1, v2, v3) = (val(0), val(1), val(2), val(3));
            let e0 = [clamp_u8((v0 * v3) >> 8), clamp_u8((v1 * v3) >> 8), clamp_u8((v2 * v3) >> 8), 255];
            let e1 = [v0 as u8, v1 as u8, v2 as u8, 255];
            (e0, e1)
        }
        8 => {
            let (v0, v1, v2, v3, v4, v5) = (val(0), val(1), val(2), val(3), val(4), val(5));
            if v1 + v3 + v5 >= v0 + v2 + v4 {
                ([v0 as u8, v2 as u8, v4 as u8, 255], [v1 as u8, v3 as u8, v5 as u8, 255])
            } else {
                (blue_contract(v1, v3, v5, 255), blue_contract(v0, v2, v4, 255))
            }
        }
        9 => {
            let (mut v0, mut v1, mut v2, mut v3, mut v4, mut v5) =
                (val(0), val(1), val(2), val(3), val(4), val(5));
            bit_transfer_signed(&mut v1, &mut v0);
            bit_transfer_signed(&mut v3, &mut v2);
            bit_transfer_signed(&mut v5, &mut v4);
            if v1 + v3 + v5 >= 0 {
                (
                    [clamp_u8(v0), clamp_u8(v2), clamp_u8(v4), 255],
                    [clamp_u8(v0 + v1), clamp_u8(v2 + v3), clamp_u8(v4 + v5), 255],
                )
            } else {
                (
                    blue_contract(v0 + v1, v2 + v3, v4 + v5, 255),
                    blue_contract(v0, v2, v4, 255),
                )
            }
        }
        10 => {
            let (v0, v1, v2, v3, v4, v5) = (val(0), val(1), val(2), val(3), val(4), val(5));
            let e0 = [clamp_u8((v0 * v3) >> 8), clamp_u8((v1 * v3) >> 8), clamp_u8((v2 * v3) >> 8), v4 as u8];
            let e1 = [v0 as u8, v1 as u8, v2 as u8, v5 as u8];
            (e0, e1)
        }
        12 => {
            let (v0, v1, v2, v3, v4, v5, v6, v7) =
                (val(0), val(1), val(2), val(3), val(4), val(5), val(6), val(7));
            if v1 + v3 + v5 >= v0 + v2 + v4 {
                ([v0 as u8, v2 as u8, v4 as u8, v6 as u8], [v1 as u8, v3 as u8, v5 as u8, v7 as u8])
            } else {
                (blue_contract(v1, v3, v5, v7), blue_contract(v0, v2, v4, v6))
            }
        }
        13 => {
            let (mut v0, mut v1, mut v2, mut v3, mut v4, mut v5, mut v6, mut v7) =
                (val(0), val(1), val(2), val(3), val(4), val(5), val(6), val(7));
            bit_transfer_signed(&mut v1, &mut v0);
            bit_transfer_signed(&mut v3, &mut v2);
            bit_transfer_signed(&mut v5, &mut v4);
            bit_transfer_signed(&mut v7, &mut v6);
            if v1 + v3 + v5 >= 0 {
                (
                    [clamp_u8(v0), clamp_u8(v2), clamp_u8(v4), clamp_u8(v6)],
                    [clamp_u8(v0 + v1), clamp_u8(v2 + v3), clamp_u8(v4 + v5), clamp_u8(v6 + v7)],
                )
            } else {
                (
                    blue_contract(v0 + v1, v2 + v3, v4 + v5, v6 + v7),
                    blue_contract(v0, v2, v4, v6),
                )
            }
        }
        _ => (ERROR_COLOR, ERROR_COLOR),
    }
}

#[inline]
fn interpolate_channel(e0: u8, e1: u8, w: u8, is_srgb_rgb: bool) -> u8 {
    let w = u32::from(w);
    if is_srgb_rgb {
        let c0 = (u32::from(e0) << 8) | 0x80;
        let c1 = (u32::from(e1) << 8) | 0x80;
        let c = (c0 * (64 - w) + c1 * w + 32) >> 6;
        (c >> 8) as u8
    } else {
        let c0 = (u32::from(e0) << 8) | u32::from(e0);
        let c1 = (u32::from(e1) << 8) | u32::from(e1);
        let c = (c0 * (64 - w) + c1 * w + 32) >> 6;
        ((c * 255 + 32768) >> 16) as u8
    }
}

fn fill_block_error(out: &mut [[u8; 4]], count: usize) {
    for px in out.iter_mut().take(count) {
        *px = ERROR_COLOR;
    }
}

/// Decodes one 16-byte ASTC 2D LDR block of footprint `bw × bh` into `out[0..bw*bh]`.
pub(crate) fn decode_block(block: &[u8; 16], bw: usize, bh: usize, srgb: bool, out: &mut [[u8; 4]]) {
    let texel_count = bw * bh;
    let lo = u64::from_le_bytes(block[0..8].try_into().unwrap());
    let hi = u64::from_le_bytes(block[8..16].try_into().unwrap());

    // Void-extent constant colour block (bits 0..9 == 0x1FC, bit 9 == 0 for 2D, bits 10..12 == 3).
    if (lo & 0x1FF) == 0x1FC {
        if ((lo >> 9) & 1) != 0 || ((lo >> 10) & 3) != 3 {
            fill_block_error(out, texel_count);
            return;
        }
        let min_s = ((lo >> 12) & 0x1FFF) as u16;
        let max_s = ((lo >> 25) & 0x1FFF) as u16;
        let min_t = ((lo >> 38) & 0x1FFF) as u16;
        let max_t = ((lo >> 51) & 0x1FFF) as u16;
        let all_ones = min_s == 0x1FFF && max_s == 0x1FFF && min_t == 0x1FFF && max_t == 0x1FFF;
        if !all_ones && (min_s >= max_s || min_t >= max_t) {
            fill_block_error(out, texel_count);
            return;
        }
        let r = u16::from_le_bytes([block[8], block[9]]);
        let g = u16::from_le_bytes([block[10], block[11]]);
        let b = u16::from_le_bytes([block[12], block[13]]);
        let a = u16::from_le_bytes([block[14], block[15]]);
        let conv_unorm = |v: u16| ((u32::from(v) * 255 + 32768) >> 16) as u8;
        let rgba = if srgb {
            [(r >> 8) as u8, (g >> 8) as u8, (b >> 8) as u8, conv_unorm(a)]
        } else {
            [conv_unorm(r), conv_unorm(g), conv_unorm(b), conv_unorm(a)]
        };
        for px in out.iter_mut().take(texel_count) {
            *px = rgba;
        }
        return;
    }

    let Some(mode) = decode_block_mode((lo & 0x7FF) as u32) else {
        fill_block_error(out, texel_count);
        return;
    };
    if mode.grid_w > bw || mode.grid_h > bh {
        fill_block_error(out, texel_count);
        return;
    }
    let planes = if mode.dual_plane { 2 } else { 1 };
    let num_weights = mode.grid_w * mode.grid_h * planes;
    if num_weights > 64 {
        fill_block_error(out, texel_count);
        return;
    }
    let weight_bits = bise_bit_count(num_weights, mode.weight_range);
    if !(24..=96).contains(&weight_bits) {
        fill_block_error(out, texel_count);
        return;
    }

    let part_count = ((lo >> 11) & 3) as usize + 1;
    if part_count == 4 && mode.dual_plane {
        fill_block_error(out, texel_count);
        return;
    }

    let mut cems = [0u8; 4];
    let (part_seed, color_start, extra_config_bits) = if part_count == 1 {
        cems[0] = get_bits(lo, hi, 13, 4) as u8;
        (0u32, 17u32, 0usize)
    } else {
        let seed = get_bits(lo, hi, 13, 10);
        let cem_hdr = get_bits(lo, hi, 23, 6);
        if (cem_hdr & 3) == 0 {
            let shared = (cem_hdr >> 2) as u8;
            cems[..part_count].fill(shared);
            (seed, 29u32, 0usize)
        } else {
            let base_class = ((cem_hdr & 3) - 1) as u8;
            let extra_bits = 3 * part_count - 4;
            let extra_start = 128 - weight_bits - extra_bits;
            let extra = get_bits(lo, hi, extra_start as u32, extra_bits as u32);
            let combined = (cem_hdr >> 2) | (extra << 4);
            let mut classes = [0u8; 4];
            for (p, cls) in classes.iter_mut().enumerate().take(part_count) {
                *cls = base_class + (((combined >> p) & 1) as u8);
            }
            let mut bit_off = part_count as u32;
            for p in 0..part_count {
                let low2 = ((combined >> bit_off) & 3) as u8;
                bit_off += 2;
                cems[p] = (classes[p] << 2) | low2;
            }
            (seed, 29u32, extra_bits)
        }
    };

    let ccs = if mode.dual_plane {
        let ccs_bit = 128 - weight_bits - extra_config_bits - 2;
        get_bits(lo, hi, ccs_bit as u32, 2) as usize
    } else {
        usize::MAX
    };

    let mut color_val_count = 0usize;
    for &cem in &cems[..part_count] {
        color_val_count += ((cem as usize >> 2) + 1) * 2;
    }
    if color_val_count > 18 {
        fill_block_error(out, texel_count);
        return;
    }

    let config_end = 128usize.saturating_sub(weight_bits + extra_config_bits + if mode.dual_plane { 2 } else { 0 });
    if config_end <= color_start as usize {
        fill_block_error(out, texel_count);
        return;
    }
    let avail_color_bits = config_end - color_start as usize;
    let mut color_range = None;
    for r in (4..=20).rev() {
        if bise_bit_count(color_val_count, r) <= avail_color_bits {
            color_range = Some(r);
            break;
        }
    }
    let Some(color_range) = color_range else {
        fill_block_error(out, texel_count);
        return;
    };

    // Decode color endpoints.
    let mut raw_colors = [0u8; 18];
    decode_bise(lo, hi, color_start, color_val_count, color_range, &mut raw_colors);
    for c in &mut raw_colors[..color_val_count] {
        *c = unquantize_color(color_range, *c);
    }
    let mut ep0 = [[0u8; 4]; 4];
    let mut ep1 = [[0u8; 4]; 4];
    let mut off = 0usize;
    for p in 0..part_count {
        let n = ((cems[p] as usize >> 2) + 1) * 2;
        let (a, b) = decode_endpoints(cems[p], &raw_colors[off..off + n]);
        ep0[p] = a;
        ep1[p] = b;
        off += n;
    }

    // Decode bit-reversed weights starting at bit 127 downwards.
    let (rlo, rhi) = reverse_128(lo, hi);
    let mut raw_weights = [0u8; 64];
    decode_bise(rlo, rhi, 0, num_weights, mode.weight_range, &mut raw_weights);
    for w in &mut raw_weights[..num_weights] {
        *w = unquantize_weight(mode.weight_range, *w);
    }

    // Weight grid infill (or direct copy when grid == block footprint).
    let gw = mode.grid_w;
    let gh = mode.grid_h;
    let ds = (1024 + bw / 2) / (bw - 1);
    let dt = (1024 + bh / 2) / (bh - 1);
    let small_block = texel_count < 31;

    for y in 0..bh {
        for x in 0..bw {
            let (w0, w1) = if gw == bw && gh == bh {
                let idx = (y * gw + x) * planes;
                (raw_weights[idx], if mode.dual_plane { raw_weights[idx + 1] } else { raw_weights[idx] })
            } else {
                let cs = ds * x;
                let ct = dt * y;
                let gs = (cs * (gw - 1) + 32) >> 6;
                let gt = (ct * (gh - 1) + 32) >> 6;
                let js = (gs >> 4).min(gw - 1);
                let fs = (gs & 0xF) as i32;
                let jt = (gt >> 4).min(gh - 1);
                let ft = (gt & 0xF) as i32;
                let w11 = (fs * ft + 8) >> 4;
                let w10 = ft - w11;
                let w01 = fs - w11;
                let w00 = 16 + w11 - fs - ft;
                let v00_i = (jt * gw + js) * planes;
                let v01_i = (jt * gw + (js + 1).min(gw - 1)) * planes;
                let v10_i = ((jt + 1).min(gh - 1) * gw + js) * planes;
                let v11_i = ((jt + 1).min(gh - 1) * gw + (js + 1).min(gw - 1)) * planes;
                let sample = |plane: usize| -> u8 {
                    let s = w00 * i32::from(raw_weights[v00_i + plane])
                        + w01 * i32::from(raw_weights[v01_i + plane])
                        + w10 * i32::from(raw_weights[v10_i + plane])
                        + w11 * i32::from(raw_weights[v11_i + plane]);
                    ((s + 8) >> 4) as u8
                };
                (sample(0), if mode.dual_plane { sample(1) } else { sample(0) })
            };
            let part = if part_count == 1 {
                0
            } else {
                select_partition(part_seed, x as u32, y as u32, part_count, small_block)
            };
            let e0 = ep0[part];
            let e1 = ep1[part];
            let mut px = [0u8; 4];
            for ch in 0..4 {
                let w = if ch == ccs { w1 } else { w0 };
                px[ch] = interpolate_channel(e0[ch], e1[ch], w, srgb && ch < 3);
            }
            out[y * bw + x] = px;
        }
    }
}

/// Decodes a tightly packed row-major ASTC 2D LDR mip level into RGBA8 bytes, enforcing
/// `max_alloc` before allocating the output buffer.
pub(crate) fn decode_image(
    width: u32,
    height: u32,
    bw: u8,
    bh: u8,
    blocks: &[u8],
    srgb: bool,
    max_alloc: u64,
) -> Result<Vec<u8>, crate::ImageError> {
    let out_len = crate::blocks::checked_rgba_bytes(width, height, max_alloc)?;
    let (bw, bh) = (bw as usize, bh as usize);
    if bw == 0 || bh == 0 || bw * bh > 144 {
        return Err(crate::ImageError("invalid ASTC block footprint".into()));
    }
    let (w, h) = (width as usize, height as usize);
    let (bx, by) = (w.div_ceil(bw), h.div_ceil(bh));
    let oom = |_| crate::ImageError("image exceeds pixel budget".into());
    let mut out = Vec::new();
    out.try_reserve_exact(out_len).map_err(oom)?;
    let strip_len = h.min(bh) * w * 4;
    let mut strip = Vec::new();
    strip.try_reserve_exact(strip_len).map_err(oom)?;
    strip.resize(strip_len, 0);
    let mut scratch = [[0u8; 4]; 144]; // max ASTC block is 12x12 = 144 texels
    for ty in 0..by {
        let rows_here = (h - ty * bh).min(bh);
        for tx in 0..bx {
            let off = (ty * bx + tx) * 16;
            if let Some(blk) = blocks.get(off..off + 16).and_then(|c| <&[u8; 16]>::try_from(c).ok()) {
                decode_block(blk, bw, bh, srgb, &mut scratch[..bw * bh]);
            } else {
                scratch[..bw * bh].fill([0; 4]);
            }
            let cols_here = (w - tx * bw).min(bw);
            for py in 0..rows_here {
                let dst = (py * w + tx * bw) * 4;
                for px in 0..cols_here {
                    strip[dst + px * 4..dst + px * 4 + 4].copy_from_slice(&scratch[py * bw + px]);
                }
            }
        }
        out.extend_from_slice(&strip[..rows_here * w * 4]);
    }
    debug_assert_eq!(out.len(), out_len);
    Ok(out)
}