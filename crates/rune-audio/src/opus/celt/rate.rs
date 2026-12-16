//! RFC 6716 §4.3.3 CELT per-band bit allocation and pulse-cache lookup.

use super::super::range::{BITRES, RangeDecoder};
use super::NB_EBANDS;
use super::tables::{
    BAND_ALLOCATION, BITALLOC_SIZE, CACHE_BITS, CACHE_CAPS, CACHE_INDEX, E_BANDS, FINE_OFFSET,
    LOG_MAX_PSEUDO, LOG_N, LOG2_FRAC_TABLE, MAX_FINE_BITS,
};

const ALLOC_STEPS: u32 = 6;

/// Maps a pseudo-pulse index (`0..=40`) to the actual PVQ pulse count `K` (`0..=128`).
#[inline]
pub const fn get_pulses(i: usize) -> usize {
    if i < 8 {
        i
    } else {
        (8 + (i & 7)) << ((i >> 3) - 1)
    }
}

/// Returns the cached pulse-cost slice for `(band, lm)` (`lm` in `-1..=3`).
#[inline]
pub(super) fn pulse_cache_row(band: usize, lm: i32) -> &'static [u8] {
    let row_idx = ((lm + 1) as usize) * NB_EBANDS + band;
    let offset = CACHE_INDEX[row_idx];
    if offset < 0 {
        &CACHE_BITS[0..1]
    } else {
        &CACHE_BITS[offset as usize..]
    }
}

/// Selects the nearest cached pseudo-pulse index for `bits` (in 1/8-bit units).
#[inline]
pub fn bits2pulses(band: usize, lm: i32, bits: i32) -> usize {
    let cache = pulse_cache_row(band, lm);
    let mut lo = 0usize;
    let mut hi = usize::from(cache[0]);
    let target = bits - 1;
    for _ in 0..LOG_MAX_PSEUDO {
        let mid = (lo + hi + 1) >> 1;
        if i32::from(cache[mid]) >= target {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let lo_bits = if lo == 0 { -1 } else { i32::from(cache[lo]) };
    if target - lo_bits <= i32::from(cache[hi]) - target {
        lo
    } else {
        hi
    }
}

/// Returns the bit cost (in 1/8-bit units) of pseudo-pulse index `pulses` for `(band, lm)`.
#[inline]
pub fn pulses2bits(band: usize, lm: i32, pulses: usize) -> i32 {
    if pulses == 0 {
        return 0;
    }
    let cache = pulse_cache_row(band, lm);
    i32::from(cache[pulses]) + 1
}

/// Initializes per-band bit-allocation caps (in 1/8-bit units) for frame `lm` and `channels`.
pub fn init_caps(cap: &mut [i32; NB_EBANDS], lm: usize, channels: usize) {
    let ch_i32 = channels as i32;
    let base = NB_EBANDS * (2 * lm + channels - 1);
    for (i, slot) in cap.iter_mut().enumerate() {
        let n = ((E_BANDS[i + 1] - E_BANDS[i]) << lm) as i32;
        *slot = ((i32::from(CACHE_CAPS[base + i]) + 64) * ch_i32 * n) >> 2;
    }
}

/// Output of [`clt_compute_allocation`].
pub struct AllocationResult {
    pub coded_bands: usize,
    pub intensity: usize,
    pub dual_stereo: bool,
    pub balance: i32,
}

struct InterpInput<'a> {
    start: usize,
    end: usize,
    skip_start: usize,
    bits1: &'a [i32; NB_EBANDS],
    bits2: &'a [i32; NB_EBANDS],
    thresh: &'a [i32; NB_EBANDS],
    cap: &'a [i32; NB_EBANDS],
    total: i32,
    skip_rsv: i32,
    intensity_rsv: i32,
    dual_stereo_rsv: i32,
    channels: usize,
    lm: usize,
}

/// Computes RFC 6716 §4.3.3 per-band PVQ and fine-energy allocations (`clt_compute_allocation`).
pub fn clt_compute_allocation(
    start: usize,
    end: usize,
    offsets: &[i32; NB_EBANDS],
    cap: &[i32; NB_EBANDS],
    alloc_trim: i32,
    mut total: i32,
    pulses: &mut [i32; NB_EBANDS],
    ebits: &mut [i32; NB_EBANDS],
    fine_priority: &mut [u8; NB_EBANDS],
    channels: usize,
    lm: usize,
    rd: &mut RangeDecoder<'_>,
) -> AllocationResult {
    total = total.max(0);
    let mut skip_start = start;
    let one_bit = 1i32 << BITRES;
    let skip_rsv = if total >= one_bit { one_bit } else { 0 };
    total -= skip_rsv;

    let mut intensity_rsv = 0i32;
    let mut dual_stereo_rsv = 0i32;
    if channels == 2 {
        intensity_rsv = LOG2_FRAC_TABLE[end - start];
        if intensity_rsv > total {
            intensity_rsv = 0;
        } else {
            total -= intensity_rsv;
            dual_stereo_rsv = if total >= one_bit { one_bit } else { 0 };
            total -= dual_stereo_rsv;
        }
    }

    let mut bits1 = [0i32; NB_EBANDS];
    let mut bits2 = [0i32; NB_EBANDS];
    let mut thresh = [0i32; NB_EBANDS];
    let mut trim_offset = [0i32; NB_EBANDS];
    let ch_i32 = channels as i32;
    let lm_i32 = lm as i32;

    for j in start..end {
        let width0 = (E_BANDS[j + 1] - E_BANDS[j]) as i32;
        thresh[j] = (ch_i32 << BITRES).max(((3 * width0) << lm << BITRES) >> 4);
        let mut trim = (ch_i32
            * width0
            * (alloc_trim - 5 - lm_i32)
            * ((end - j - 1) as i32)
            * (1i32 << (lm as u32 + BITRES)))
            >> 6;
        if (width0 << lm) == 1 {
            trim -= ch_i32 << BITRES;
        }
        trim_offset[j] = trim;
    }

    let mut lo = 1i32;
    let mut hi = (BITALLOC_SIZE - 1) as i32;
    while lo <= hi {
        let mid = (lo + hi) >> 1;
        let row = (mid as usize) * NB_EBANDS;
        let mut done = false;
        let mut psum = 0i32;
        for j in (start..end).rev() {
            let width0 = (E_BANDS[j + 1] - E_BANDS[j]) as i32;
            let mut bitsj = ((ch_i32 * width0 * BAND_ALLOCATION[row + j]) << lm) >> 2;
            if bitsj > 0 {
                bitsj = (bitsj + trim_offset[j]).max(0);
            }
            bitsj += offsets[j];
            if bitsj >= thresh[j] || done {
                done = true;
                psum += bitsj.min(cap[j]);
            } else if bitsj >= (ch_i32 << BITRES) {
                psum += ch_i32 << BITRES;
            }
        }
        if psum > total {
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
    }
    let hi_row = lo as usize;
    let lo_row = (lo - 1) as usize;

    for j in start..end {
        let width0 = (E_BANDS[j + 1] - E_BANDS[j]) as i32;
        let mut bits1j = ((ch_i32 * width0 * BAND_ALLOCATION[lo_row * NB_EBANDS + j]) << lm) >> 2;
        let mut bits2j = if hi_row >= BITALLOC_SIZE {
            cap[j]
        } else {
            ((ch_i32 * width0 * BAND_ALLOCATION[hi_row * NB_EBANDS + j]) << lm) >> 2
        };
        if bits1j > 0 {
            bits1j = (bits1j + trim_offset[j]).max(0);
        }
        if bits2j > 0 {
            bits2j = (bits2j + trim_offset[j]).max(0);
        }
        if lo_row > 0 {
            bits1j += offsets[j];
        }
        bits2j += offsets[j];
        if offsets[j] > 0 {
            skip_start = j;
        }
        bits1[j] = bits1j;
        bits2[j] = (bits2j - bits1j).max(0);
    }

    interp_bits2pulses(
        &InterpInput {
            start,
            end,
            skip_start,
            bits1: &bits1,
            bits2: &bits2,
            thresh: &thresh,
            cap,
            total,
            skip_rsv,
            intensity_rsv,
            dual_stereo_rsv,
            channels,
            lm,
        },
        pulses,
        ebits,
        fine_priority,
        rd,
    )
}

fn interp_bits2pulses(
    inp: &InterpInput<'_>,
    bits: &mut [i32; NB_EBANDS],
    ebits: &mut [i32; NB_EBANDS],
    fine_priority: &mut [u8; NB_EBANDS],
    rd: &mut RangeDecoder<'_>,
) -> AllocationResult {
    let ch_i32 = inp.channels as i32;
    let stereo_shift = u32::from(inp.channels > 1);
    let alloc_floor = ch_i32 << BITRES;
    let one_bit = 1i32 << BITRES;
    let log_m = (inp.lm as i32) << BITRES;

    let mut lo = 0i32;
    let mut hi = 1i32 << ALLOC_STEPS;
    for _ in 0..ALLOC_STEPS {
        let mid = (lo + hi) >> 1;
        let mut psum = 0i32;
        let mut done = false;
        for j in (inp.start..inp.end).rev() {
            let tmp = inp.bits1[j] + ((mid * inp.bits2[j]) >> ALLOC_STEPS);
            if tmp >= inp.thresh[j] || done {
                done = true;
                psum += tmp.min(inp.cap[j]);
            } else if tmp >= alloc_floor {
                psum += alloc_floor;
            }
        }
        if psum > inp.total {
            hi = mid;
        } else {
            lo = mid;
        }
    }

    let mut psum = 0i32;
    let mut done = false;
    for j in (inp.start..inp.end).rev() {
        let mut tmp = inp.bits1[j] + ((lo * inp.bits2[j]) >> ALLOC_STEPS);
        if tmp < inp.thresh[j] && !done {
            tmp = if tmp >= alloc_floor { alloc_floor } else { 0 };
        } else {
            done = true;
        }
        tmp = tmp.min(inp.cap[j]);
        bits[j] = tmp;
        psum += tmp;
    }

    let mut total = inp.total;
    let mut intensity_rsv = inp.intensity_rsv;
    let mut dual_stereo_rsv = inp.dual_stereo_rsv;
    let mut coded_bands = inp.end;
    loop {
        let j = coded_bands - 1;
        if j <= inp.skip_start {
            total += inp.skip_rsv;
            break;
        }
        let span = (E_BANDS[coded_bands] - E_BANDS[inp.start]) as i32;
        let left = total - psum;
        let percoeff = left / span;
        let rem_left = left - span * percoeff;
        let rem = (rem_left - (E_BANDS[j] - E_BANDS[inp.start]) as i32).max(0);
        let band_width = (E_BANDS[coded_bands] - E_BANDS[j]) as i32;
        let mut band_bits = bits[j] + percoeff * band_width + rem;
        if band_bits >= inp.thresh[j].max(alloc_floor + one_bit) {
            if rd.dec_bit_logp(1) != 0 {
                break;
            }
            psum += one_bit;
            band_bits -= one_bit;
        }
        psum -= bits[j] + intensity_rsv;
        if intensity_rsv > 0 {
            intensity_rsv = LOG2_FRAC_TABLE[j - inp.start];
        }
        psum += intensity_rsv;
        if band_bits >= alloc_floor {
            psum += alloc_floor;
            bits[j] = alloc_floor;
        } else {
            bits[j] = 0;
        }
        coded_bands -= 1;
    }

    let intensity = if intensity_rsv > 0 {
        inp.start + rd.dec_uint((coded_bands + 1 - inp.start) as u32) as usize
    } else {
        0
    };
    if intensity <= inp.start {
        total += dual_stereo_rsv;
        dual_stereo_rsv = 0;
    }
    let dual_stereo = if dual_stereo_rsv > 0 {
        rd.dec_bit_logp(1) != 0
    } else {
        false
    };

    let span = (E_BANDS[coded_bands] - E_BANDS[inp.start]) as i32;
    let mut left = total - psum;
    let percoeff = left / span;
    left -= span * percoeff;
    for j in inp.start..coded_bands {
        bits[j] += percoeff * (E_BANDS[j + 1] - E_BANDS[j]) as i32;
    }
    for j in inp.start..coded_bands {
        let tmp = left.min((E_BANDS[j + 1] - E_BANDS[j]) as i32);
        bits[j] += tmp;
        left -= tmp;
    }

    let mut balance = 0i32;
    for j in inp.start..coded_bands {
        let n = ((E_BANDS[j + 1] - E_BANDS[j]) << inp.lm) as i32;
        let bit = bits[j] + balance;
        let mut excess = if n > 1 {
            let excess = (bit - inp.cap[j]).max(0);
            bits[j] = bit - excess;
            let extra_dof = i32::from(inp.channels == 2 && n > 2 && !dual_stereo && j < intensity);
            let den = ch_i32 * n + extra_dof;
            let nclogn = den * (LOG_N[j] + log_m);
            let mut offset = (nclogn >> 1) - den * FINE_OFFSET;
            if n == 2 {
                offset += (den << BITRES) >> 2;
            }
            if bits[j] + offset < ((den * 2) << BITRES) {
                offset += nclogn >> 2;
            } else if bits[j] + offset < ((den * 3) << BITRES) {
                offset += nclogn >> 3;
            }
            let mut eb = (bits[j] + offset + (den << (BITRES - 1))).max(0);
            eb = (eb / den) >> BITRES;
            if ch_i32 * eb > (bits[j] >> BITRES) {
                eb = (bits[j] >> stereo_shift) >> BITRES;
            }
            eb = eb.min(MAX_FINE_BITS);
            ebits[j] = eb;
            fine_priority[j] = u8::from(eb * (den << BITRES) >= bits[j] + offset);
            bits[j] -= (ch_i32 * eb) << BITRES;
            excess
        } else {
            let ex = (bit - alloc_floor).max(0);
            bits[j] = bit - ex;
            ebits[j] = 0;
            fine_priority[j] = 1;
            ex
        };
        if excess > 0 {
            let extra_fine = (excess >> (stereo_shift + BITRES)).min(MAX_FINE_BITS - ebits[j]);
            ebits[j] += extra_fine;
            let extra_bits = (extra_fine * ch_i32) << BITRES;
            fine_priority[j] = u8::from(extra_bits >= excess - balance);
            excess -= extra_bits;
        }
        balance = excess;
    }

    for j in coded_bands..inp.end {
        let eb = (bits[j] >> stereo_shift) >> BITRES;
        ebits[j] = eb;
        bits[j] = 0;
        fine_priority[j] = u8::from(eb < 1);
    }

    AllocationResult {
        coded_bands,
        intensity,
        dual_stereo,
        balance,
    }
}
