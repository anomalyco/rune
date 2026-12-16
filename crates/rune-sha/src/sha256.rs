//! FIPS 180-4 SHA-256 incremental and one-shot hashing.

use core::fmt;

use crate::ct::{wipe_bytes, wipe_u32};

const BLOCK_BYTES: usize = 64;
const DIGEST_BYTES: usize = 32;
const PAD_THRESHOLD: usize = BLOCK_BYTES - 8;

/// Initial hash values: first 32 bits of the fractional parts of the square roots of the first 8
/// primes `2..=19` (FIPS 180-4 Section 5.3.3).
const H0: [u32; 8] = [
    0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a,
    0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19,
];

/// Round constants: first 32 bits of the fractional parts of the cube roots of the first 64 primes
/// `2..=311` (FIPS 180-4 Section 4.2.2).
const K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5,
    0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
    0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3,
    0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
    0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc,
    0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
    0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
    0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13,
    0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
    0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3,
    0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
    0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5,
    0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208,
    0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
];

/// Incremental FIPS 180-4 SHA-256 hasher.
///
/// Accepts arbitrary byte chunks via [`Self::update`] and tracks message length modulo 2^64 bits
/// using a `u64` counter. Internal state is redacted in [`fmt::Debug`] and wiped on [`Self::reset`]
/// and [`Drop`].
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; BLOCK_BYTES],
    block_len: usize,
    bit_len: u64,
}

impl Sha256 {
    /// Input block size in bytes (512 bits).
    pub const BLOCK_LEN: usize = BLOCK_BYTES;

    /// Output digest size in bytes (256 bits).
    pub const DIGEST_LEN: usize = DIGEST_BYTES;

    /// Creates a new SHA-256 hasher initialized to the FIPS 180-4 IV.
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

    /// Consumes the hasher and returns the 32-byte SHA-256 digest.
    #[must_use]
    #[inline]
    pub fn finalize(mut self) -> [u8; 32] {
        self.finalize_reset()
    }

    /// Returns the 32-byte SHA-256 digest and resets the hasher to its initial state for reuse.
    #[must_use]
    pub fn finalize_reset(&mut self) -> [u8; 32] {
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
        for (word, slot) in self.state.iter().zip(out.chunks_exact_mut(4)) {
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

    /// Computes the 32-byte SHA-256 digest of `data` in a single call.
    #[must_use]
    #[inline]
    pub fn digest(data: impl AsRef<[u8]>) -> [u8; 32] {
        sha256(data.as_ref())
    }

    fn update_slice(&mut self, mut data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.bit_len = self.bit_len.wrapping_add((data.len() as u64).wrapping_mul(8));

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

impl Default for Sha256 {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sha256").finish_non_exhaustive()
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        wipe_u32(&mut self.state);
        wipe_bytes(&mut self.block);
        self.block_len = 0;
        self.bit_len = 0;
    }
}

/// Computes the 32-byte FIPS 180-4 SHA-256 digest of `data`.
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update_slice(data);
    hasher.finalize()
}

fn compress(state: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for (slot, word) in w[..16].iter_mut().zip(block.chunks_exact(4)) {
        *slot = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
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
