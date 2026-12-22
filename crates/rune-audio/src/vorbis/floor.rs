//! Vorbis I Floor 1 configuration, packet decoding, and piecewise-linear synthesis (Vorbis I §7.2).

use super::VorbisError;
use super::bits::{BitReader, ilog};
use super::codebook::Codebook;
use super::tables::{FLOOR1_FROMDB_INVERSE_TABLE, FLOOR1_RANGES};

/// Maximum number of X-axis anchor points permitted in a Floor 1 header (Vorbis I §7.2.2).
pub const MAX_FLOOR1_VALUES: usize = 65;

#[derive(Clone, Copy, Debug)]
struct Floor1Class {
    dimensions: u8,
    subclasses: u8,
    masterbook: u8,
    subclass_books: [i16; 8],
}

impl Default for Floor1Class {
    fn default() -> Self {
        Self {
            dimensions: 1,
            subclasses: 0,
            masterbook: 0,
            subclass_books: [-1; 8],
        }
    }
}

/// Parsed Floor 1 configuration with precomputed sort order and neighbor indices.
#[derive(Clone, Debug)]
pub struct Floor1 {
    partitions: usize,
    partition_class_list: [u8; 32],
    classes: [Floor1Class; 16],
    multiplier: u8,
    values: usize,
    x_list: [u16; MAX_FLOOR1_VALUES],
    sorted_order: [u8; MAX_FLOOR1_VALUES],
    low_neighbor: [u8; MAX_FLOOR1_VALUES],
    high_neighbor: [u8; MAX_FLOOR1_VALUES],
}

impl Floor1 {
    /// Parses a Floor 1 body (after reading the 16-bit `floor_type == 1` tag).
    pub fn parse(reader: &mut BitReader<'_>, codebook_count: usize) -> Result<Self, VorbisError> {
        let partitions = reader.read_bits(5)? as usize;
        let mut partition_class_list = [0u8; 32];
        let mut max_class: Option<usize> = None;
        for slot in &mut partition_class_list[..partitions] {
            let cls = reader.read_bits(4)? as u8;
            *slot = cls;
            let cls_idx = usize::from(cls);
            max_class = Some(max_class.map_or(cls_idx, |m| m.max(cls_idx)));
        }

        let class_count = max_class.map_or(0, |m| m + 1);
        let mut classes = [Floor1Class::default(); 16];
        for cls in &mut classes[..class_count] {
            let dimensions = (reader.read_bits(3)? + 1) as u8;
            let subclasses = reader.read_bits(2)? as u8;
            let masterbook = if subclasses > 0 {
                let book = reader.read_bits(8)? as u8;
                if usize::from(book) >= codebook_count {
                    return Err(VorbisError::InvalidHeader);
                }
                book
            } else {
                0
            };
            let mut subclass_books = [-1i16; 8];
            let sub_count = 1usize << subclasses;
            for book_slot in &mut subclass_books[..sub_count] {
                let raw = (reader.read_bits(8)? as i16) - 1;
                if raw >= 0 && (raw as usize) >= codebook_count {
                    return Err(VorbisError::InvalidHeader);
                }
                *book_slot = raw;
            }
            *cls = Floor1Class {
                dimensions,
                subclasses,
                masterbook,
                subclass_books,
            };
        }

        let multiplier = (reader.read_bits(2)? + 1) as u8;
        let rangebits = reader.read_bits(4)?;
        let mut x_list = [0u16; MAX_FLOOR1_VALUES];
        x_list[0] = 0;
        x_list[1] = 1u16 << rangebits;
        let mut values = 2usize;
        for &cls_id in &partition_class_list[..partitions] {
            let dims = usize::from(classes[usize::from(cls_id)].dimensions);
            if values + dims > MAX_FLOOR1_VALUES {
                return Err(VorbisError::InvalidHeader);
            }
            for _ in 0..dims {
                x_list[values] = reader.read_bits(rangebits)? as u16;
                values += 1;
            }
        }

        // Small in-place insertion sort over `0..values` (at most 65 indices).
        let mut sorted_order = [0u8; MAX_FLOOR1_VALUES];
        for (i, slot) in sorted_order[..values].iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 1..values {
            let key = sorted_order[i];
            let key_x = x_list[usize::from(key)];
            let mut j = i;
            while j > 0 && x_list[usize::from(sorted_order[j - 1])] > key_x {
                sorted_order[j] = sorted_order[j - 1];
                j -= 1;
            }
            sorted_order[j] = key;
        }

        // Vorbis I §7.2.2 forbids duplicate `x_list` entries.
        for i in 1..values {
            let prev = x_list[usize::from(sorted_order[i - 1])];
            let curr = x_list[usize::from(sorted_order[i])];
            if prev == curr {
                return Err(VorbisError::InvalidHeader);
            }
        }

        let mut low_neighbor = [0u8; MAX_FLOOR1_VALUES];
        let mut high_neighbor = [0u8; MAX_FLOOR1_VALUES];
        for i in 2..values {
            let xi = x_list[i];
            let mut best_lo_x = 0u16;
            let mut best_lo_i = 0u8;
            let mut best_hi_x = u16::MAX;
            let mut best_hi_i = 1u8;
            for (k, &xk) in x_list[..i].iter().enumerate() {
                if xk < xi && xk >= best_lo_x {
                    best_lo_x = xk;
                    best_lo_i = k as u8;
                }
                if xk > xi && xk <= best_hi_x {
                    best_hi_x = xk;
                    best_hi_i = k as u8;
                }
            }
            low_neighbor[i] = best_lo_i;
            high_neighbor[i] = best_hi_i;
        }

        Ok(Self {
            partitions,
            partition_class_list,
            classes,
            multiplier,
            values,
            x_list,
            sorted_order,
            low_neighbor,
            high_neighbor,
        })
    }

    /// Reads quantized Floor 1 anchor values into `y_out`.
    ///
    /// Returns `Ok(false)` when the channel is flagged unused or end-of-packet is hit while
    /// reading the floor (Vorbis I §7.2.3).
    pub fn decode_packet(
        &self,
        reader: &mut BitReader<'_>,
        codebooks: &[Codebook],
        y_out: &mut [u32; MAX_FLOOR1_VALUES],
    ) -> Result<bool, VorbisError> {
        if reader.read_bit_or_eof() != Some(true) {
            return Ok(false);
        }
        let range = i32::from(FLOOR1_RANGES[usize::from(self.multiplier - 1)]);
        let bits = ilog(range - 1);
        let Ok(y0) = reader.read_bits(bits) else {
            return Ok(false);
        };
        let Ok(y1) = reader.read_bits(bits) else {
            return Ok(false);
        };
        y_out[0] = y0;
        y_out[1] = y1;

        let mut offset = 2usize;
        for &cls_id in &self.partition_class_list[..self.partitions] {
            let cls = &self.classes[usize::from(cls_id)];
            let cdim = usize::from(cls.dimensions);
            let cbits = cls.subclasses;
            let csub = (1u32 << cbits) - 1;
            let mut cval = if cbits > 0 {
                match codebooks[usize::from(cls.masterbook)].decode_scalar_or_eof(reader)? {
                    Some(v) => v,
                    None => return Ok(false),
                }
            } else {
                0
            };
            for j in 0..cdim {
                let book = cls.subclass_books[(cval & csub) as usize];
                cval >>= cbits;
                if book >= 0 {
                    let Some(val) = codebooks[book as usize].decode_scalar_or_eof(reader)? else {
                        return Ok(false);
                    };
                    y_out[offset + j] = val;
                } else {
                    y_out[offset + j] = 0;
                }
            }
            offset += cdim;
        }
        Ok(true)
    }

    /// Synthesizes the piecewise-linear Floor 1 envelope and multiplies it directly into
    /// `spectrum` (Vorbis I §7.2.4, §4.3.6).
    pub fn synthesize_and_mul(&self, y_raw: &[u32; MAX_FLOOR1_VALUES], spectrum: &mut [f32]) {
        let range = i64::from(FLOOR1_RANGES[usize::from(self.multiplier - 1)]);
        let max_y = (range - 1).max(0);
        let mult = i64::from(self.multiplier);
        let mut step2 = [false; MAX_FLOOR1_VALUES];
        let mut final_y = [0i64; MAX_FLOOR1_VALUES];
        step2[0] = true;
        step2[1] = true;
        final_y[0] = i64::from(y_raw[0]).clamp(0, max_y);
        final_y[1] = i64::from(y_raw[1]).clamp(0, max_y);

        for i in 2..self.values {
            let lo = usize::from(self.low_neighbor[i]);
            let hi = usize::from(self.high_neighbor[i]);
            let predicted = render_point(
                i64::from(self.x_list[lo]),
                final_y[lo],
                i64::from(self.x_list[hi]),
                final_y[hi],
                i64::from(self.x_list[i]),
            );
            let val = i64::from(y_raw[i]);
            let highroom = range - predicted;
            let lowroom = predicted;
            let room = highroom.min(lowroom) * 2;
            if val != 0 {
                step2[lo] = true;
                step2[hi] = true;
                step2[i] = true;
                if val >= room {
                    final_y[i] = if highroom > lowroom {
                        val - lowroom + predicted
                    } else {
                        predicted - val + highroom - 1
                    };
                } else {
                    final_y[i] = if (val & 1) != 0 {
                        predicted - ((val + 1) >> 1)
                    } else {
                        predicted + (val >> 1)
                    };
                }
            } else {
                step2[i] = false;
                final_y[i] = predicted;
            }
            final_y[i] = final_y[i].clamp(0, max_y);
        }

        let mut hx = 0usize;
        let mut lx = 0usize;
        let mut ly = final_y[usize::from(self.sorted_order[0])] * mult;
        for &idx_u8 in &self.sorted_order[1..self.values] {
            let idx = usize::from(idx_u8);
            if step2[idx] {
                let hy = final_y[idx] * mult;
                hx = usize::from(self.x_list[idx]);
                render_line_with(lx, ly, hx, hy, spectrum, |dst, gain| *dst *= gain);
                lx = hx;
                ly = hy;
            }
        }
        let n = spectrum.len();
        if hx < n {
            render_line_with(hx, ly, n, ly, spectrum, |dst, gain| *dst *= gain);
        }
    }
}

/// Computes the integer-interpolated `y` coordinate at `x` along `(x0, y0)..(x1, y1)`
/// (Vorbis I §9.2.6).
#[inline]
pub const fn render_point(x0: i64, y0: i64, x1: i64, y1: i64, x: i64) -> i64 {
    let dy = (y1 as i128) - (y0 as i128);
    let adx = (x1 as i128) - (x0 as i128);
    if adx == 0 {
        return y0;
    }
    let dx = (x as i128) - (x0 as i128);
    let mag = (dy.unsigned_abs() * dx.unsigned_abs()) / adx.unsigned_abs();
    let step = if mag > i128::MAX as u128 {
        i128::MAX
    } else {
        mag as i128
    };
    let neg = (dx < 0) ^ (adx < 0) ^ (dy < 0);
    let res = if neg {
        (y0 as i128).saturating_sub(step)
    } else {
        (y0 as i128).saturating_add(step)
    };
    if res < i64::MIN as i128 {
        i64::MIN
    } else if res > i64::MAX as i128 {
        i64::MAX
    } else {
        res as i64
    }
}

/// Renders a Floor 1 Bresenham-style line segment into `out[x0..x1.min(out.len())]` using
/// [`FLOOR1_FROMDB_INVERSE_TABLE`] (Vorbis I §9.2.7).
#[allow(dead_code)] // Used by #[path] integration tests.
pub fn render_line(x0: usize, y0: i32, x1: usize, y1: i32, out: &mut [f32]) {
    render_line_with(x0, i64::from(y0), x1, i64::from(y1), out, |dst, gain| {
        *dst = gain;
    });
}

#[inline]
fn render_line_with(
    x0: usize,
    y0: i64,
    x1: usize,
    y1: i64,
    out: &mut [f32],
    mut apply: impl FnMut(&mut f32, f32),
) {
    let limit = x1.min(out.len());
    if x0 >= limit {
        return;
    }
    if y0 == y1 {
        let gain = FLOOR1_FROMDB_INVERSE_TABLE[y0.clamp(0, 255) as usize];
        for slot in &mut out[x0..limit] {
            apply(slot, gain);
        }
        return;
    }
    let dx = x1 - x0;
    if dx <= i32::MAX as usize && i32::try_from(y0).is_ok() && i32::try_from(y1).is_ok() {
        let dy = y1 - y0;
        let adx = dx as i64;
        let base = dy / adx;
        let sy = if dy < 0 { base - 1 } else { base + 1 };
        let ady = dy.abs() - base.abs() * adx;
        let mut y = y0;
        let mut err = 0i64;
        apply(
            &mut out[x0],
            FLOOR1_FROMDB_INVERSE_TABLE[y.clamp(0, 255) as usize],
        );
        for slot in &mut out[(x0 + 1)..limit] {
            err += ady;
            if err >= adx {
                err -= adx;
                y += sy;
            } else {
                y += base;
            }
            apply(slot, FLOOR1_FROMDB_INVERSE_TABLE[y.clamp(0, 255) as usize]);
        }
        return;
    }
    let dy = i128::from(y1) - i128::from(y0);
    let adx = dx as i128;
    let base = dy / adx;
    let sy = if dy < 0 { base - 1 } else { base + 1 };
    let ady = dy.abs() - base.abs() * adx;
    let mut y = i128::from(y0);
    let mut err = 0i128;
    apply(
        &mut out[x0],
        FLOOR1_FROMDB_INVERSE_TABLE[y.clamp(0, 255) as usize],
    );
    for slot in &mut out[(x0 + 1)..limit] {
        err += ady;
        if err >= adx {
            err -= adx;
            y += sy;
        } else {
            y += base;
        }
        apply(slot, FLOOR1_FROMDB_INVERSE_TABLE[y.clamp(0, 255) as usize]);
    }
}

#[cfg(test)]
#[path = "fast_decode_tests.rs"]
mod fast_decode_tests;
