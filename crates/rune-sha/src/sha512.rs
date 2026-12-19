//! FIPS 180-4 SHA-512 incremental and one-shot hashing.

#![forbid(unsafe_code)]

use core::fmt;

use crate::ct::{wipe_bytes, wipe_u64};

const BLOCK_BYTES: usize = 128;
const DIGEST_BYTES: usize = 64;
const PAD_THRESHOLD: usize = BLOCK_BYTES - 16;

/// Initial hash values: first 64 bits of the fractional parts of the square roots of the first 8
/// primes `2..=19` (FIPS 180-4 Section 5.3.5).
const H0: [u64; 8] = [
    0x6a09_e667_f3bc_c908, 0xbb67_ae85_84ca_a73b, 0x3c6e_f372_fe94_f82b, 0xa54f_f53a_5f1d_36f1,
    0x510e_527f_ade6_82d1, 0x9b05_688c_2b3e_6c1f, 0x1f83_d9ab_fb41_bd6b, 0x5be0_cd19_137e_2179,
];

/// Round constants: first 64 bits of the fractional parts of the cube roots of the first 80 primes
/// `2..=409` (FIPS 180-4 Section 4.2.3).
const K: [u64; 80] = [
    0x428a_2f98_d728_ae22, 0x7137_4491_23ef_65cd, 0xb5c0_fbcf_ec4d_3b2f, 0xe9b5_dba5_8189_dbbc,
    0x3956_c25b_f348_b538, 0x59f1_11f1_b605_d019, 0x923f_82a4_af19_4f9b, 0xab1c_5ed5_da6d_8118,
    0xd807_aa98_a303_0242, 0x1283_5b01_4570_6fbe, 0x2431_85be_4ee4_b28c, 0x550c_7dc3_d5ff_b4e2,
    0x72be_5d74_f27b_896f, 0x80de_b1fe_3b16_96b1, 0x9bdc_06a7_25c7_1235, 0xc19b_f174_cf69_2694,
    0xe49b_69c1_9ef1_4ad2, 0xefbe_4786_384f_25e3, 0x0fc1_9dc6_8b8c_d5b5, 0x240c_a1cc_77ac_9c65,
    0x2de9_2c6f_592b_0275, 0x4a74_84aa_6ea6_e483, 0x5cb0_a9dc_bd41_fbd4, 0x76f9_88da_8311_53b5,
    0x983e_5152_ee66_dfab, 0xa831_c66d_2db4_3210, 0xb003_27c8_98fb_213f, 0xbf59_7fc7_beef_0ee4,
    0xc6e0_0bf3_3da8_8fc2, 0xd5a7_9147_930a_a725, 0x06ca_6351_e003_826f, 0x1429_2967_0a0e_6e70,
    0x27b7_0a85_46d2_2ffc, 0x2e1b_2138_5c26_c926, 0x4d2c_6dfc_5ac4_2aed, 0x5338_0d13_9d95_b3df,
    0x650a_7354_8baf_63de, 0x766a_0abb_3c77_b2a8, 0x81c2_c92e_47ed_aee6, 0x9272_2c85_1482_353b,
    0xa2bf_e8a1_4cf1_0364, 0xa81a_664b_bc42_3001, 0xc24b_8b70_d0f8_9791, 0xc76c_51a3_0654_be30,
    0xd192_e819_d6ef_5218, 0xd699_0624_5565_a910, 0xf40e_3585_5771_202a, 0x106a_a070_32bb_d1b8,
    0x19a4_c116_b8d2_d0c8, 0x1e37_6c08_5141_ab53, 0x2748_774c_df8e_eb99, 0x34b0_bcb5_e19b_48a8,
    0x391c_0cb3_c5c9_5a63, 0x4ed8_aa4a_e341_8acb, 0x5b9c_ca4f_7763_e373, 0x682e_6ff3_d6b2_b8a3,
    0x748f_82ee_5def_b2fc, 0x78a5_636f_4317_2f60, 0x84c8_7814_a1f0_ab72, 0x8cc7_0208_1a64_39ec,
    0x90be_fffa_2363_1e28, 0xa450_6ceb_de82_bde9, 0xbef9_a3f7_b2c6_7915, 0xc671_78f2_e372_532b,
    0xca27_3ece_ea26_619c, 0xd186_b8c7_21c0_c207, 0xeada_7dd6_cde0_eb1e, 0xf57d_4f7f_ee6e_d178,
    0x06f0_67aa_7217_6fba, 0x0a63_7dc5_a2c8_98a6, 0x113f_9804_bef9_0dae, 0x1b71_0b35_131c_471b,
    0x28db_77f5_2304_7d84, 0x32ca_ab7b_40c7_2493, 0x3c9e_be0a_15c9_bebc, 0x431d_67c4_9c10_0d4c,
    0x4cc5_d4be_cb3e_42b6, 0x597f_299c_fc65_7e2a, 0x5fcb_6fab_3ad6_faec, 0x6c44_198c_4a47_5817,
];

/// Incremental FIPS 180-4 SHA-512 hasher.
///
/// Accepts arbitrary byte chunks via [`Self::update`] and tracks message length modulo 2^128 bits
/// using a `u128` counter. Internal state is redacted in [`fmt::Debug`] and wiped on
/// [`Self::reset`] and [`Drop`].
#[derive(Clone)]
pub struct Sha512 {
    state: [u64; 8],
    block: [u8; BLOCK_BYTES],
    block_len: usize,
    bit_len: u128,
}

impl Sha512 {
    /// Input block size in bytes (1024 bits).
    pub const BLOCK_LEN: usize = BLOCK_BYTES;

    /// Output digest size in bytes (512 bits).
    pub const DIGEST_LEN: usize = DIGEST_BYTES;

    /// Creates a new SHA-512 hasher initialized to the FIPS 180-4 IV.
    #[must_use]
    #[inline]
    pub const fn new() -> Self {
        Self {
            state: H0,
            block: [0u8; BLOCK_BYTES],
            block_len: 0,
            bit_len: 0,
        }
    }

    /// Feeds `data` into the hasher.
    #[inline]
    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        self.update_slice(data.as_ref());
    }

    /// Feeds `data` into the hasher and returns it for chaining.
    #[must_use]
    #[inline]
    pub fn chain_update(mut self, data: impl AsRef<[u8]>) -> Self {
        self.update_slice(data.as_ref());
        self
    }

    /// Consumes the hasher and returns the 64-byte SHA-512 digest.
    #[must_use]
    #[inline]
    pub fn finalize(mut self) -> [u8; 64] {
        self.finalize_reset()
    }

    /// Returns the 64-byte SHA-512 digest and resets the hasher to its initial state for reuse.
    #[must_use]
    pub fn finalize_reset(&mut self) -> [u8; 64] {
        // Invariant: `self.block_len < BLOCK_BYTES` holds on entry.
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > PAD_THRESHOLD {
            self.block[self.block_len..BLOCK_BYTES].fill(0);
            compress(&mut self.state, &self.block);
            self.block_len = 0;
        }
        self.block[self.block_len..PAD_THRESHOLD].fill(0);
        self.block[PAD_THRESHOLD..BLOCK_BYTES].copy_from_slice(&self.bit_len.to_be_bytes());
        compress(&mut self.state, &self.block);

        let mut out = [0u8; DIGEST_BYTES];
        for (word, slot) in self.state.iter().zip(out.chunks_exact_mut(8)) {
            slot.copy_from_slice(&word.to_be_bytes());
        }
        self.reset();
        out
    }

    /// Wipes buffered input bytes and resets the hasher to its initial IV.
    #[inline]
    pub fn reset(&mut self) {
        wipe_bytes(&mut self.block);
        self.state = H0;
        self.block_len = 0;
        self.bit_len = 0;
    }

    /// Computes the 64-byte SHA-512 digest of `data` in a single call.
    #[must_use]
    #[inline]
    pub fn digest(data: impl AsRef<[u8]>) -> [u8; 64] {
        sha512(data.as_ref())
    }

    fn update_slice(&mut self, mut data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.bit_len = self.bit_len.wrapping_add((data.len() as u128).wrapping_mul(8));

        if self.block_len > 0 {
            let take = (BLOCK_BYTES - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == BLOCK_BYTES {
                compress(&mut self.state, &self.block);
                self.block_len = 0;
            }
        }

        let mut chunks = data.chunks_exact(BLOCK_BYTES);
        for chunk in &mut chunks {
            compress(&mut self.state, chunk);
        }

        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.block[..rem.len()].copy_from_slice(rem);
            self.block_len = rem.len();
        }
    }
}

impl Default for Sha512 {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Sha512 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sha512").finish_non_exhaustive()
    }
}

impl Drop for Sha512 {
    fn drop(&mut self) {
        wipe_u64(&mut self.state);
        wipe_bytes(&mut self.block);
        self.block_len = 0;
        self.bit_len = 0;
    }
}

/// Computes the 64-byte FIPS 180-4 SHA-512 digest of `data`.
#[must_use]
pub fn sha512(data: &[u8]) -> [u8; 64] {
    let mut hasher = Sha512::new();
    hasher.update_slice(data);
    hasher.finalize()
}

fn compress(state: &mut [u64; 8], block: &[u8]) {
    let mut w = [0u64; 80];
    for (slot, word) in w[..16].iter_mut().zip(block.chunks_exact(8)) {
        *slot = u64::from_be_bytes([
            word[0], word[1], word[2], word[3], word[4], word[5], word[6], word[7],
        ]);
    }
    for i in 16..80 {
        let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
        let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..80 {
        let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
        let ch = (e & f) ^ (!e & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}
