#![forbid(unsafe_code)]
//! RFC 9649 Section 3.4.2 canonical prefix-code construction and bitstream encoding for VP8L.

use crate::ImageError;

/// Maximum VP8L symbol prefix-code length (RFC 9649 Section 3.4.2).
const MAX_CODE_LEN: usize = 15;
/// Maximum VP8L code-length-alphabet prefix-code length (3-bit header field).
const MAX_CL_LEN: usize = 7;
const NUM_CL_CODES: usize = 19;
const DEFAULT_CODE_LEN: u8 = 8;

/// RFC 9649 Section 3.4.2 code-length-code transmission order.
const CODE_LEN_ORDER: [usize; NUM_CL_CODES] =
    [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// LSB-first bitstream writer for VP8L payloads.
pub(super) struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    buf: u64,
    bits: u32,
}

impl<'a> BitWriter<'a> {
    #[inline]
    pub(super) fn new(out: &'a mut Vec<u8>) -> Self {
        Self { out, buf: 0, bits: 0 }
    }

    #[inline]
    pub(super) fn write_bits(&mut self, val: u32, n: u32) {
        debug_assert!(n <= 24);
        self.buf |= (u64::from(val) & ((1u64 << n) - 1)) << self.bits;
        self.bits += n;
        while self.bits >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    #[inline]
    pub(super) fn finish(mut self) {
        if self.bits > 0 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf = 0;
            self.bits = 0;
        }
    }
}

/// RLE token for a normal VP8L prefix-code length table.
#[derive(Clone, Copy)]
struct ClToken {
    sym: u8,
    extra_bits: u8,
    extra_val: u8,
}

/// Encodable VP8L prefix-code tree (1-symbol, 2-symbol, or canonical length-limited `<= 15` bits).
pub(super) enum PrefixCode {
    /// Single symbol; consumes 0 bits per emitted symbol.
    Single(u16),
    /// Two sorted symbols (`s0 < s1`); consumes 1 bit per emitted symbol (`0 => s0`, `1 => s1`).
    Two(u16, u16),
    /// Canonical prefix code with bit-reversed LSB-first codes (`1..=15` bits).
    Canonical {
        lengths: Vec<u8>,
        codes: Vec<u16>,
    },
}

impl PrefixCode {
    /// Builds a length-limited (`<= 15` bits) prefix code from per-symbol frequency `counts`.
    pub(super) fn from_counts(counts: &[u32]) -> Result<Self, ImageError> {
        let mut active: Vec<(u64, u16)> = Vec::new();
        for (sym, &c) in counts.iter().enumerate() {
            if c > 0 {
                active.push((u64::from(c), sym as u16));
            }
        }
        match active.len() {
            0 => Ok(Self::Single(0)),
            1 => Ok(Self::Single(active[0].1)),
            2 => {
                let (s0, s1) = (active[0].1, active[1].1);
                debug_assert!(s0 < s1);
                Ok(Self::Two(s0, s1))
            }
            _ => {
                let lengths = package_merge(&mut active, counts.len(), MAX_CODE_LEN)?;
                let codes = build_canonical_codes(&lengths, MAX_CODE_LEN)?;
                Ok(Self::Canonical { lengths, codes })
            }
        }
    }

    /// Returns the total data bits needed to encode all symbols counted in `counts`.
    pub(super) fn data_bits(&self, counts: &[u32]) -> usize {
        match self {
            Self::Single(_) => 0,
            Self::Two(s0, s1) => {
                let c0 = counts.get(usize::from(*s0)).copied().unwrap_or(0) as usize;
                let c1 = counts.get(usize::from(*s1)).copied().unwrap_or(0) as usize;
                c0 + c1
            }
            Self::Canonical { lengths, .. } => {
                let mut total = 0usize;
                for (&c, &l) in counts.iter().zip(lengths.iter()) {
                    total += (c as usize) * usize::from(l);
                }
                total
            }
        }
    }

    /// Writes the RFC 9649 prefix-code header and returns the number of bits written.
    pub(super) fn write_header(&self, bw: &mut BitWriter<'_>, alphabet_size: usize) -> usize {
        match self {
            Self::Single(sym) if *sym < 256 => write_simple_one(bw, *sym as u8),
            Self::Single(sym) => {
                // Simple codes only encode 8-bit symbols (`0..256`); use a normal 1-symbol code.
                let mut lengths = vec![0u8; alphabet_size];
                lengths[usize::from(*sym)] = 1;
                write_normal_header(bw, &lengths)
            }
            Self::Two(s0, s1) if *s1 < 256 => write_simple_two(bw, *s0 as u8, *s1 as u8),
            Self::Two(s0, s1) => {
                let mut lengths = vec![0u8; alphabet_size];
                lengths[usize::from(*s0)] = 1;
                lengths[usize::from(*s1)] = 1;
                write_normal_header(bw, &lengths)
            }
            Self::Canonical { lengths, .. } => {
                debug_assert_eq!(lengths.len(), alphabet_size);
                write_normal_header(bw, lengths)
            }
        }
    }

    /// Computes exact header bit length without writing to an output buffer.
    pub(super) fn header_bits(&self, alphabet_size: usize) -> usize {
        let mut scratch = Vec::new();
        let mut bw = BitWriter::new(&mut scratch);
        self.write_header(&mut bw, alphabet_size)
    }

    /// Writes one symbol's prefix code into `bw`.
    #[inline]
    pub(super) fn write_symbol(&self, bw: &mut BitWriter<'_>, sym: u16) {
        match self {
            Self::Single(_) => {}
            Self::Two(_, s1) => bw.write_bits(u32::from(sym == *s1), 1),
            Self::Canonical { lengths, codes } => {
                let idx = usize::from(sym);
                let len = u32::from(lengths[idx]);
                debug_assert!(len > 0 && len <= MAX_CODE_LEN as u32);
                bw.write_bits(u32::from(codes[idx]), len);
            }
        }
    }
}

fn write_first_simple(bw: &mut BitWriter<'_>, s0: u8) -> usize {
    if s0 <= 1 {
        bw.write_bits(0, 1);
        bw.write_bits(u32::from(s0), 1);
        2
    } else {
        bw.write_bits(1, 1);
        bw.write_bits(u32::from(s0), 8);
        9
    }
}

fn write_simple_one(bw: &mut BitWriter<'_>, s0: u8) -> usize {
    bw.write_bits(1, 1); // simple code
    bw.write_bits(0, 1); // 1 symbol
    2 + write_first_simple(bw, s0)
}

fn write_simple_two(bw: &mut BitWriter<'_>, s0: u8, s1: u8) -> usize {
    bw.write_bits(1, 1); // simple code
    bw.write_bits(1, 1); // 2 symbols
    let b = write_first_simple(bw, s0);
    bw.write_bits(u32::from(s1), 8);
    2 + b + 8
}

/// RLE-encodes `lengths` using RFC 9649 code-length symbols `0..=18`.
fn rle_encode_lengths(lengths: &[u8]) -> Vec<ClToken> {
    let mut tokens = Vec::with_capacity(lengths.len() / 2 + 8);
    let mut prev_non_zero = DEFAULT_CODE_LEN;
    let mut i = 0usize;
    let n = lengths.len();

    while i < n {
        let v = lengths[i];
        let mut run = 1usize;
        while i + run < n && lengths[i + run] == v {
            run += 1;
        }
        if v == 0 {
            let mut rem = run;
            while rem >= 11 {
                let take = rem.min(138);
                tokens.push(ClToken { sym: 18, extra_bits: 7, extra_val: (take - 11) as u8 });
                rem -= take;
            }
            if rem >= 3 {
                tokens.push(ClToken { sym: 17, extra_bits: 3, extra_val: (rem - 3) as u8 });
                rem = 0;
            }
            for _ in 0..rem {
                tokens.push(ClToken { sym: 0, extra_bits: 0, extra_val: 0 });
            }
        } else {
            let mut rem = run;
            if v != prev_non_zero {
                tokens.push(ClToken { sym: v, extra_bits: 0, extra_val: 0 });
                prev_non_zero = v;
                rem -= 1;
            }
            while rem >= 3 {
                let take = rem.min(6);
                tokens.push(ClToken { sym: 16, extra_bits: 2, extra_val: (take - 3) as u8 });
                rem -= take;
            }
            for _ in 0..rem {
                tokens.push(ClToken { sym: v, extra_bits: 0, extra_val: 0 });
            }
        }
        i += run;
    }
    tokens
}

fn write_normal_header(bw: &mut BitWriter<'_>, lengths: &[u8]) -> usize {
    let tokens = rle_encode_lengths(lengths);
    let mut cl_counts = [0u32; NUM_CL_CODES];
    for t in &tokens {
        cl_counts[usize::from(t.sym)] += 1;
    }

    let mut active: Vec<(u64, u16)> = Vec::with_capacity(NUM_CL_CODES);
    for (sym, &c) in cl_counts.iter().enumerate() {
        if c > 0 {
            active.push((u64::from(c), sym as u16));
        }
    }

    let mut cl_lengths = [0u8; NUM_CL_CODES];
    match active.len() {
        0 => {
            cl_lengths[0] = 1;
            cl_lengths[1] = 1;
        }
        1 => {
            // Pair a lone code-length symbol with an unused sibling so every RFC 9649 decoder
            // builds a complete 2-symbol code-length tree with zero 1-symbol edge cases.
            let s0 = usize::from(active[0].1);
            let s1 = if s0 == 0 { 1 } else { 0 };
            cl_lengths[s0] = 1;
            cl_lengths[s1] = 1;
        }
        2 => {
            cl_lengths[usize::from(active[0].1)] = 1;
            cl_lengths[usize::from(active[1].1)] = 1;
        }
        _ => {
            let built = package_merge(&mut active, NUM_CL_CODES, MAX_CL_LEN)
                .expect("19-symbol code-length table fits in memory");
            cl_lengths.copy_from_slice(&built);
        }
    }
    let cl_codes = build_canonical_codes(&cl_lengths, MAX_CL_LEN)
        .expect("19-symbol canonical table fits in memory");

    let mut num_cl = 4usize;
    for (idx, &slot) in CODE_LEN_ORDER.iter().enumerate() {
        if cl_lengths[slot] != 0 {
            num_cl = num_cl.max(idx + 1);
        }
    }

    let mut bits = 0usize;
    bw.write_bits(0, 1); // normal canonical code
    bw.write_bits((num_cl - 4) as u32, 4);
    bits += 5;
    for &slot in &CODE_LEN_ORDER[..num_cl] {
        bw.write_bits(u32::from(cl_lengths[slot]), 3);
        bits += 3;
    }
    bw.write_bits(0, 1); // use_max_symbol = false
    bits += 1;

    for t in &tokens {
        let sym = usize::from(t.sym);
        let len = u32::from(cl_lengths[sym]);
        bw.write_bits(u32::from(cl_codes[sym]), len);
        bits += len as usize;
        if t.extra_bits > 0 {
            bw.write_bits(u32::from(t.extra_val), u32::from(t.extra_bits));
            bits += usize::from(t.extra_bits);
        }
    }
    bits
}

/// Optimal length-limited Huffman code lengths via Package-Merge (`active.len() >= 3`).
///
/// Guarantees `1 <= lengths[sym] <= max_bits` for every active symbol and an exact Kraft sum
/// `sum(2^(max_bits - len)) == 2^max_bits`.
pub(super) fn package_merge(
    active: &mut [(u64, u16)],
    alphabet_size: usize,
    max_bits: usize,
) -> Result<Vec<u8>, ImageError> {
    let k = active.len();
    debug_assert!(k >= 3 && k <= (1usize << max_bits));
    active.sort_unstable_by_key(|&(w, sym)| (w, sym));

    let max_items = 2 * k - 2;
    let stride = max_items + 1;

    let mut leaf_prefix = Vec::new();
    leaf_prefix
        .try_reserve_exact(max_bits * stride)
        .map_err(|_| ImageError("WebP encoder exceeded available memory".into()))?;
    leaf_prefix.resize(max_bits * stride, 0u16);

    let mut prev_weights: Vec<u64> = Vec::new();
    let mut cur_weights: Vec<u64> = Vec::new();
    prev_weights
        .try_reserve_exact(max_items)
        .map_err(|_| ImageError("WebP encoder exceeded available memory".into()))?;
    cur_weights
        .try_reserve_exact(max_items)
        .map_err(|_| ImageError("WebP encoder exceeded available memory".into()))?;

    for level in 0..max_bits {
        cur_weights.clear();
        let row = &mut leaf_prefix[level * stride..(level + 1) * stride];
        let num_pkgs = prev_weights.len() / 2;
        let mut li = 0usize;
        let mut pi = 0usize;
        let mut count = 0usize;
        row[0] = 0;

        while count < max_items && (li < k || pi < num_pkgs) {
            let take_leaf = if pi >= num_pkgs {
                true
            } else if li >= k {
                false
            } else {
                let pkg_w = prev_weights[2 * pi] + prev_weights[2 * pi + 1];
                active[li].0 <= pkg_w
            };
            if take_leaf {
                cur_weights.push(active[li].0);
                li += 1;
            } else {
                let pkg_w = prev_weights[2 * pi] + prev_weights[2 * pi + 1];
                cur_weights.push(pkg_w);
                pi += 1;
            }
            count += 1;
            row[count] = li as u16;
        }
        core::mem::swap(&mut prev_weights, &mut cur_weights);
    }

    let mut leaf_lens = vec![0u8; k];
    let mut need = max_items;
    for level in (0..max_bits).rev() {
        if need == 0 {
            break;
        }
        let a = usize::from(leaf_prefix[level * stride + need]);
        for l in &mut leaf_lens[..a] {
            *l += 1;
        }
        let b = need - a;
        need = 2 * b;
    }

    let mut lengths = Vec::new();
    lengths
        .try_reserve_exact(alphabet_size)
        .map_err(|_| ImageError("WebP encoder exceeded available memory".into()))?;
    lengths.resize(alphabet_size, 0u8);
    for (i, &(_, sym)) in active.iter().enumerate() {
        lengths[usize::from(sym)] = leaf_lens[i];
    }

    #[cfg(debug_assertions)]
    {
        let kraft: u32 = lengths
            .iter()
            .filter(|&&l| l > 0)
            .map(|&l| 1u32 << (max_bits - usize::from(l)))
            .sum();
        debug_assert_eq!(kraft, 1u32 << max_bits, "Package-Merge must yield exact Kraft sum");
    }

    Ok(lengths)
}

/// Assigns bit-reversed LSB-first canonical codes from `lengths`.
pub(super) fn build_canonical_codes(
    lengths: &[u8],
    max_bits: usize,
) -> Result<Vec<u16>, ImageError> {
    let mut count = [0u16; MAX_CODE_LEN + 1];
    for &l in lengths {
        if l > 0 {
            debug_assert!(usize::from(l) <= max_bits);
            count[usize::from(l)] += 1;
        }
    }

    let mut next_code = [0u32; MAX_CODE_LEN + 1];
    let mut code = 0u32;
    for bits in 1..=max_bits {
        code = (code + u32::from(count[bits - 1])) << 1;
        next_code[bits] = code;
    }

    let mut codes = Vec::new();
    codes
        .try_reserve_exact(lengths.len())
        .map_err(|_| ImageError("WebP encoder exceeded available memory".into()))?;
    codes.resize(lengths.len(), 0u16);

    for (sym, &l) in lengths.iter().enumerate() {
        if l == 0 {
            continue;
        }
        let len = usize::from(l);
        let c = next_code[len];
        next_code[len] += 1;
        codes[sym] = (c as u16).reverse_bits() >> (16 - len);
    }
    Ok(codes)
}
