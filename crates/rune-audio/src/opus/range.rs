//! RFC 6716 §4.1 arithmetic range decoder matching libopus `entdec.c`, `entcode.c`, and
//! `laplace.c` bit-for-bit.

/// RFC 6716 §4.1 / libopus `entcode.h` range coder constants.
pub const EC_SYM_BITS: u32 = 8;
pub const EC_SYM_MAX: u32 = (1 << EC_SYM_BITS) - 1;
pub const EC_CODE_BITS: u32 = 32;
pub const EC_CODE_SHIFT: u32 = EC_CODE_BITS - EC_SYM_BITS - 1;
pub const EC_CODE_TOP: u32 = 1 << (EC_CODE_BITS - 1);
pub const EC_CODE_BOT: u32 = EC_CODE_TOP >> EC_SYM_BITS;
pub const EC_CODE_EXTRA: u32 = ((EC_CODE_BITS - 2) % EC_SYM_BITS) + 1;
pub const EC_UINT_BITS: u32 = 8;
pub const EC_WINDOW_SIZE: u32 = 32;
pub const EC_MAX_RAW_BITS: u32 = EC_WINDOW_SIZE - EC_SYM_BITS + 1;
pub const BITRES: u32 = 3;

/// RFC 6716 §4.1.4 / libopus `laplace.c` tail constants (total frequency `32_768`).
pub const LAPLACE_LOG_MINP: u32 = 0;
pub const LAPLACE_MINP: u32 = 1 << LAPLACE_LOG_MINP;
pub const LAPLACE_NMIN: u32 = 16;

const LAPLACE_TOTAL: u32 = 32_768;
const LAPLACE_MAX_FS0: u32 = LAPLACE_TOTAL - LAPLACE_MINP * (2 * LAPLACE_NMIN);
const LAPLACE_MAX_DECAY: u32 = 11_456;
const LAPLACE_DECAY_SCALE: u32 = 16_384;
const INIT_BITS: i32 =
    (EC_CODE_BITS + 1 - ((EC_CODE_BITS - EC_CODE_EXTRA) / EC_SYM_BITS) * EC_SYM_BITS) as i32;

/// RFC 6716 §4.1 arithmetic range decoder with backwards raw trailing-bit reader.
///
/// Reads past either end of `buf` yield virtual zero bytes (RFC 6716 §4.1.1). Detect overrun via
/// `self.tell() > (self.storage() * 8) as i32` and invalid `dec_uint` tails via [`Self::error`].
#[derive(Clone, Debug)]
pub struct RangeDecoder<'a> {
    buf: &'a [u8],
    end_offs: usize,
    end_window: u32,
    nend_bits: u32,
    nbits_total: i32,
    offs: usize,
    rng: u32,
    val: u32,
    ext: u32,
    rem: u32,
    error: bool,
}

impl<'a> RangeDecoder<'a> {
    /// Initializes a range decoder over `buf` (`ec_dec_init`, RFC 6716 §4.1.1).
    pub fn new(buf: &'a [u8]) -> Self {
        let mut dec = Self {
            buf,
            end_offs: 0,
            end_window: 0,
            nend_bits: 0,
            nbits_total: INIT_BITS,
            offs: 0,
            rng: 1 << EC_CODE_EXTRA,
            val: 0,
            ext: 0,
            rem: 0,
            error: false,
        };
        dec.rem = dec.read_byte();
        dec.val = dec.rng - 1 - (dec.rem >> (EC_SYM_BITS - EC_CODE_EXTRA));
        dec.normalize();
        dec
    }

    pub const fn storage(&self) -> usize {
        self.buf.len()
    }
    pub const fn range(&self) -> u32 {
        self.rng
    }
    pub const fn val(&self) -> u32 {
        self.val
    }
    pub const fn error(&self) -> bool {
        self.error
    }

    /// Shrinks the active buffer slice from the end (RFC 6716 §4.5.1 hybrid redundancy).
    #[inline]
    pub(super) fn shrink_storage(&mut self, bytes: usize) {
        debug_assert_eq!(self.end_offs, 0);
        debug_assert_eq!(self.nend_bits, 0);
        let new_len = self.buf.len().saturating_sub(bytes);
        self.buf = &self.buf[..new_len];
        self.offs = self.offs.min(new_len);
    }

    /// Returns whole bits consumed so far, rounded up (`ec_tell`, RFC 6716 §4.1.5).
    pub const fn tell(&self) -> i32 {
        self.nbits_total - ilog(self.rng) as i32
    }

    /// Returns bits consumed so far in eighths of a bit (`ec_tell_frac`, RFC 6716 §4.1.5).
    pub const fn tell_frac(&self) -> u32 {
        let nbits = (self.nbits_total as u32) << BITRES;
        let mut l = ilog(self.rng);
        if l < 16 {
            return nbits.wrapping_sub(l << BITRES);
        }
        let mut r = self.rng >> (l - 16);
        let mut i = 0;
        while i < BITRES {
            r = (r * r) >> 15;
            let bit = r >> 16;
            l = (l << 1) | bit;
            r >>= bit;
            i += 1;
        }
        nbits.wrapping_sub(l)
    }

    /// Computes cumulative frequency for total `ft` (`ec_decode`); follow with [`Self::update`].
    #[inline]
    pub fn decode(&mut self, ft: u32) -> u32 {
        if ft == 0 {
            self.ext = 1;
            self.error = true;
            return 0;
        }
        self.ext = self.rng / ft;
        if self.ext == 0 {
            self.ext = 1;
            self.error = true;
        }
        ft - (self.val / self.ext).saturating_add(1).min(ft)
    }

    /// Computes cumulative frequency for total `1 << bits` (`ec_decode_bin`).
    #[inline]
    pub fn decode_bin(&mut self, bits: u32) -> u32 {
        if bits == 0 {
            self.ext = self.rng.max(1);
            return 0;
        }
        if bits >= u32::BITS {
            self.ext = 1;
            self.error = true;
            return 0;
        }
        self.ext = self.rng >> bits;
        if self.ext == 0 {
            self.ext = 1;
            self.error = true;
        }
        let ft = 1u32 << bits;
        ft - (self.val / self.ext).saturating_add(1).min(ft)
    }

    /// Narrows and renormalizes the range after `decode` or `decode_bin` (`ec_dec_update`).
    #[inline]
    pub fn update(&mut self, fl: u32, fh: u32, ft: u32) {
        debug_assert!(fl < fh && fh <= ft);
        let s = self.ext.wrapping_mul(ft - fh);
        self.val = self.val.wrapping_sub(s);
        self.rng = if fl > 0 {
            self.ext.wrapping_mul(fh - fl)
        } else {
            self.rng.wrapping_sub(s)
        };
        self.normalize();
    }

    /// Decodes a single bit with `P(1) = 2^(-logp)` (`ec_dec_bit_logp`).
    #[inline]
    pub fn dec_bit_logp(&mut self, logp: u32) -> u32 {
        if logp == 0 || logp >= u32::BITS {
            self.error = true;
            return 0;
        }
        let (r, d) = (self.rng, self.val);
        let s = r >> logp;
        let ret = d < s;
        if !ret {
            self.val = d.wrapping_sub(s);
        }
        let next_rng = if ret { s } else { r.wrapping_sub(s) };
        if next_rng == 0 {
            self.rng = 1;
            self.error = true;
        } else {
            self.rng = next_rng;
        }
        self.normalize();
        u32::from(ret)
    }

    /// Decodes a symbol index using an inverse CDF (`icdf[k] = (1 << ftb) - fh[k]`, ending in `0`).
    #[inline]
    pub fn dec_icdf(&mut self, icdf: &[u8], ftb: u32) -> usize {
        if icdf.is_empty() || ftb >= u32::BITS {
            self.error = true;
            return 0;
        }
        let (mut s, d) = (self.rng, self.val);
        let r = s >> ftb;
        let (mut t, mut ret) = (s, 0usize);
        for (i, &entry) in icdf.iter().enumerate() {
            t = s;
            s = r.wrapping_mul(u32::from(entry));
            ret = i;
            if d >= s {
                break;
            }
        }
        if t <= s {
            self.val = 0;
            self.rng = self.rng.max(1);
            self.error = true;
            self.normalize();
            return ret;
        }
        self.val = d.wrapping_sub(s);
        self.rng = t - s;
        self.normalize();
        ret
    }

    /// Decodes a uniform integer in `0..ft` (`ec_dec_uint`), clamping and setting `error` if a
    /// split raw tail pushes the value past `ft - 1`. Returns `0` for `ft <= 1`.
    #[inline]
    pub fn dec_uint(&mut self, ft: u32) -> u32 {
        if ft <= 1 {
            return 0;
        }
        let ft_m1 = ft - 1;
        let ftb = ilog(ft_m1);
        if ftb > EC_UINT_BITS {
            let raw_bits = ftb - EC_UINT_BITS;
            let top = (ft_m1 >> raw_bits) + 1;
            let s = self.decode(top);
            self.update(s, s + 1, top);
            let t = (s << raw_bits) | self.dec_bits(raw_bits);
            if t <= ft_m1 {
                return t;
            }
            self.error = true;
            ft_m1
        } else {
            let s = self.decode(ft);
            self.update(s, s + 1, ft);
            s
        }
    }

    /// Reads `bits` raw bits (LSB-first) from the end of `buf` (`ec_dec_bits`, RFC 6716 §4.1.2).
    /// Widths `26..=32` are split into `25` then `bits - 25`.
    #[inline]
    pub fn dec_bits(&mut self, bits: u32) -> u32 {
        debug_assert!(bits <= u32::BITS);
        if bits == 0 {
            return 0;
        }
        if bits <= EC_MAX_RAW_BITS {
            return self.dec_bits_chunk(bits);
        }
        let bits = bits.min(u32::BITS);
        let lo = self.dec_bits_chunk(EC_MAX_RAW_BITS);
        lo | (self.dec_bits_chunk(bits - EC_MAX_RAW_BITS) << EC_MAX_RAW_BITS)
    }

    /// Decodes a signed Laplace-distributed scalar (`ec_laplace_decode`, RFC 6716 §4.1.4).
    /// `fs` is `P(0) * 32_768` and `decay` is Q14 (`0..=11_456`).
    #[inline]
    pub fn dec_laplace(&mut self, mut fs: u32, decay: u32) -> i32 {
        debug_assert!(fs <= LAPLACE_MAX_FS0 && decay <= LAPLACE_MAX_DECAY);
        let fm = self.decode_bin(15);
        let (mut val, mut fl) = (0i32, 0u32);
        if fm >= fs {
            val += 1;
            fl = fs;
            fs = ((LAPLACE_MAX_FS0.saturating_sub(fs) * LAPLACE_DECAY_SCALE.saturating_sub(decay))
                >> 15)
                + LAPLACE_MINP;
            while fs > LAPLACE_MINP && fm >= fl + 2 * fs {
                fs *= 2;
                fl += fs;
                fs = (((fs - 2 * LAPLACE_MINP) * decay) >> 15) + LAPLACE_MINP;
                val += 1;
            }
            if fs <= LAPLACE_MINP {
                let di = (fm - fl) >> (LAPLACE_LOG_MINP + 1);
                val += di as i32;
                fl += 2 * di * LAPLACE_MINP;
            }
            if fm < fl + fs {
                val = -val;
            } else {
                fl += fs;
            }
        }
        let fh = (fl + fs).min(LAPLACE_TOTAL);
        debug_assert!(fl < LAPLACE_TOTAL && fs > 0 && fl <= fm && fm < fh);
        self.update(fl, fh, LAPLACE_TOTAL);
        val
    }

    fn dec_bits_chunk(&mut self, bits: u32) -> u32 {
        let (mut window, mut available) = (self.end_window, self.nend_bits);
        if available < bits {
            loop {
                window |= self.read_byte_from_end() << available;
                available += EC_SYM_BITS;
                if available > EC_WINDOW_SIZE - EC_SYM_BITS {
                    break;
                }
            }
        }
        let ret = window & ((1u32 << bits) - 1);
        self.end_window = window >> bits;
        self.nend_bits = available - bits;
        self.nbits_total = self.nbits_total.saturating_add(bits as i32);
        ret
    }

    #[inline]
    fn normalize(&mut self) {
        while self.rng > 0 && self.rng <= EC_CODE_BOT {
            self.nbits_total = self.nbits_total.saturating_add(EC_SYM_BITS as i32);
            self.rng <<= EC_SYM_BITS;
            let mut sym = self.rem;
            self.rem = self.read_byte();
            sym = ((sym << EC_SYM_BITS) | self.rem) >> (EC_SYM_BITS - EC_CODE_EXTRA);
            self.val =
                (self.val << EC_SYM_BITS).wrapping_add(EC_SYM_MAX & !sym) & (EC_CODE_TOP - 1);
        }
    }

    fn read_byte(&mut self) -> u32 {
        let b = self.buf.get(self.offs).copied().unwrap_or(0);
        self.offs = (self.offs + 1).min(self.buf.len());
        u32::from(b)
    }

    fn read_byte_from_end(&mut self) -> u32 {
        if self.end_offs >= self.buf.len() {
            return 0;
        }
        self.end_offs += 1;
        u32::from(self.buf[self.buf.len() - self.end_offs])
    }
}

const fn ilog(x: u32) -> u32 {
    u32::BITS - x.leading_zeros()
}
