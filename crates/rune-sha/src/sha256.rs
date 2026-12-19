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
            compress_blocks(&mut self.state, &self.block);
            self.block_len = 0;
        }
        self.block[self.block_len..PAD_THRESHOLD].fill(0);
        self.block[PAD_THRESHOLD..BLOCK_BYTES].copy_from_slice(&self.bit_len.to_be_bytes());
        compress_blocks(&mut self.state, &self.block);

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
                compress_blocks(&mut self.state, &self.block);
                self.block_len = 0;
            }
        }

        let full_len = data.len() - (data.len() % BLOCK_BYTES);
        if full_len > 0 {
            compress_blocks(&mut self.state, &data[..full_len]);
        }

        let rem = &data[full_len..];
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

#[cfg(all(
    target_arch = "x86_64",
    target_endian = "little",
    target_feature = "sha",
    target_feature = "sse4.1",
    target_feature = "ssse3",
))]
#[inline]
fn compress_blocks(state: &mut [u32; 8], data: &[u8]) {
    #[allow(unsafe_code)]
    // SAFETY: `sha`, `sse4.1`, and `ssse3` are statically enabled for this target.
    unsafe {
        hw::compress_blocks_x86_sha_ni(state, data);
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_endian = "little",
    feature = "std",
    not(all(
        target_feature = "sha",
        target_feature = "sse4.1",
        target_feature = "ssse3",
    )),
))]
#[inline]
fn compress_blocks(state: &mut [u32; 8], data: &[u8]) {
    if hw::has_x86_sha_ni() {
        #[allow(unsafe_code)]
        // SAFETY: `has_x86_sha_ni` verified runtime `sha`, `sse4.1`, and `ssse3` support.
        unsafe {
            hw::compress_blocks_x86_sha_ni(state, data);
        }
    } else {
        compress_blocks_scalar(state, data);
    }
}

#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "sha2",
))]
#[inline]
fn compress_blocks(state: &mut [u32; 8], data: &[u8]) {
    #[allow(unsafe_code)]
    // SAFETY: `sha2` (along with baseline `neon`) is statically enabled for this target.
    unsafe {
        hw::compress_blocks_aarch64_sha2(state, data);
    }
}

#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    feature = "std",
    not(target_feature = "sha2"),
))]
#[inline]
fn compress_blocks(state: &mut [u32; 8], data: &[u8]) {
    if hw::has_aarch64_sha2() {
        #[allow(unsafe_code)]
        // SAFETY: `has_aarch64_sha2` verified runtime `sha2` support (with baseline `neon`).
        unsafe {
            hw::compress_blocks_aarch64_sha2(state, data);
        }
    } else {
        compress_blocks_scalar(state, data);
    }
}

#[cfg(not(any(
    all(
        target_arch = "x86_64",
        target_endian = "little",
        any(
            feature = "std",
            all(
                target_feature = "sha",
                target_feature = "sse4.1",
                target_feature = "ssse3",
            ),
        ),
    ),
    all(
        target_arch = "aarch64",
        target_endian = "little",
        any(feature = "std", target_feature = "sha2"),
    ),
)))]
#[inline]
fn compress_blocks(state: &mut [u32; 8], data: &[u8]) {
    compress_blocks_scalar(state, data);
}

#[cfg(any(
    test,
    not(any(
        all(
            target_arch = "x86_64",
            target_endian = "little",
            target_feature = "sha",
            target_feature = "sse4.1",
            target_feature = "ssse3",
        ),
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "sha2",
        ),
    )),
))]
fn compress_blocks_scalar(state: &mut [u32; 8], data: &[u8]) {
    for block in data.chunks_exact(BLOCK_BYTES) {
        compress_scalar(state, block);
    }
}

#[cfg(any(
    test,
    not(any(
        all(
            target_arch = "x86_64",
            target_endian = "little",
            target_feature = "sha",
            target_feature = "sse4.1",
            target_feature = "ssse3",
        ),
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "sha2",
        ),
    )),
))]
fn compress_scalar(state: &mut [u32; 8], block: &[u8]) {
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

#[cfg(all(
    target_arch = "x86_64",
    target_endian = "little",
    any(
        test,
        feature = "std",
        all(
            target_feature = "sha",
            target_feature = "sse4.1",
            target_feature = "ssse3",
        ),
    ),
))]
mod hw {
    use core::arch::x86_64::{
        __m128i, _mm_add_epi32, _mm_alignr_epi8, _mm_blend_epi16, _mm_loadu_si128, _mm_set_epi64x,
        _mm_sha256msg1_epu32, _mm_sha256msg2_epu32, _mm_sha256rnds2_epu32, _mm_shuffle_epi8,
        _mm_shuffle_epi32, _mm_storeu_si128,
    };

    use super::{BLOCK_BYTES, K};

    #[cfg(all(
        feature = "std",
        not(all(
            target_feature = "sha",
            target_feature = "sse4.1",
            target_feature = "ssse3",
        )),
    ))]
    #[inline(always)]
    pub(super) fn has_x86_sha_ni() -> bool {
        use core::sync::atomic::{AtomicU8, Ordering};

        // 0 = uninitialized, 1 = unavailable, 2 = available.
        static SUPPORTED: AtomicU8 = AtomicU8::new(0);
        let cached = SUPPORTED.load(Ordering::Relaxed);
        if cached != 0 {
            return cached == 2;
        }
        detect_x86_sha_ni(&SUPPORTED)
    }

    #[cfg(all(
        feature = "std",
        not(all(
            target_feature = "sha",
            target_feature = "sse4.1",
            target_feature = "ssse3",
        )),
    ))]
    #[cold]
    #[inline(never)]
    fn detect_x86_sha_ni(slot: &core::sync::atomic::AtomicU8) -> bool {
        let on = std::arch::is_x86_feature_detected!("sha")
            && std::arch::is_x86_feature_detected!("sse4.1")
            && std::arch::is_x86_feature_detected!("ssse3");
        slot.store(
            if on { 2 } else { 1 },
            core::sync::atomic::Ordering::Relaxed,
        );
        on
    }

    /// Compresses all complete 64-byte blocks in `data` into `state` using x86_64 SHA-NI.
    ///
    /// # Safety
    ///
    /// The caller must ensure the current CPU supports `sha`, `sse4.1`, and `ssse3`.
    #[allow(unsafe_code)]
    #[target_feature(enable = "sha,sse4.1,ssse3")]
    pub(super) unsafe fn compress_blocks_x86_sha_ni(state: &mut [u32; 8], data: &[u8]) {
        if data.len() < BLOCK_BYTES {
            return;
        }

        // SAFETY: Caller guarantees `sha`, `sse4.1`, and `ssse3` (plus baseline `sse2`).
        // `state` holds 8 `u32` words (32 bytes), `K` holds 64 `u32` words (256 bytes, read at
        // offsets `0, 4, ..., 60` in 16-byte chunks), and each `block` from `chunks_exact(64)`
        // holds 64 readable bytes. All loads and stores are unaligned (`loadu`/`storeu`).
        unsafe {
            // Byte-swap each 32-bit big-endian input word into little-endian lane order.
            let shuf_mask = _mm_set_epi64x(0x0c0d_0e0f_0809_0a0b, 0x0405_0607_0001_0203);
            let k_ptr = K.as_ptr();

            // Pack `[A, B, C, D]` and `[E, F, G, H]` into SHA-NI lane order:
            //   state0 = [F, E, B, A]  (lane 3 = A, lane 2 = B, lane 1 = E, lane 0 = F)
            //   state1 = [H, G, D, C]  (lane 3 = C, lane 2 = D, lane 1 = G, lane 0 = H)
            let abcd = _mm_loadu_si128(state.as_ptr().cast::<__m128i>());
            let efgh = _mm_loadu_si128(state.as_ptr().add(4).cast::<__m128i>());
            let badc = _mm_shuffle_epi32::<0xb1>(abcd);
            let hgfe = _mm_shuffle_epi32::<0x1b>(efgh);
            let mut state0 = _mm_alignr_epi8::<8>(badc, hgfe);
            let mut state1 = _mm_blend_epi16::<0xf0>(hgfe, badc);

            macro_rules! rounds4 {
                ($m:expr, $k_off:expr) => {{
                    let mut msg =
                        _mm_add_epi32($m, _mm_loadu_si128(k_ptr.add($k_off).cast::<__m128i>()));
                    state1 = _mm_sha256rnds2_epu32(state1, state0, msg);
                    msg = _mm_shuffle_epi32::<0x0e>(msg);
                    state0 = _mm_sha256rnds2_epu32(state0, state1, msg);
                }};
            }

            macro_rules! schedule {
                ($m0:expr, $m1:expr, $m2:expr, $m3:expr) => {{
                    let t0 = _mm_sha256msg1_epu32($m0, $m1);
                    let t1 = _mm_alignr_epi8::<4>($m3, $m2);
                    _mm_sha256msg2_epu32(_mm_add_epi32(t0, t1), $m3)
                }};
            }

            for block in data.chunks_exact(BLOCK_BYTES) {
                let ptr = block.as_ptr();
                let abef_save = state0;
                let cdgh_save = state1;

                let mut m0 = _mm_shuffle_epi8(_mm_loadu_si128(ptr.cast::<__m128i>()), shuf_mask);
                let mut m1 =
                    _mm_shuffle_epi8(_mm_loadu_si128(ptr.add(16).cast::<__m128i>()), shuf_mask);
                let mut m2 =
                    _mm_shuffle_epi8(_mm_loadu_si128(ptr.add(32).cast::<__m128i>()), shuf_mask);
                let mut m3 =
                    _mm_shuffle_epi8(_mm_loadu_si128(ptr.add(48).cast::<__m128i>()), shuf_mask);

                rounds4!(m0, 0);
                rounds4!(m1, 4);
                rounds4!(m2, 8);
                rounds4!(m3, 12);

                let mut i = 16;
                while i < 64 {
                    let next = schedule!(m0, m1, m2, m3);
                    m0 = m1;
                    m1 = m2;
                    m2 = m3;
                    m3 = next;
                    rounds4!(m3, i);
                    i += 4;
                }

                state0 = _mm_add_epi32(state0, abef_save);
                state1 = _mm_add_epi32(state1, cdgh_save);
            }

            // Unpack `[F, E, B, A]` and `[H, G, D, C]` back into `[A, B, C, D, E, F, G, H]`.
            let abef = _mm_shuffle_epi32::<0x1b>(state0);
            let ghcd = _mm_shuffle_epi32::<0xb1>(state1);
            let out_abcd = _mm_blend_epi16::<0xf0>(abef, ghcd);
            let out_efgh = _mm_alignr_epi8::<8>(ghcd, abef);
            _mm_storeu_si128(state.as_mut_ptr().cast::<__m128i>(), out_abcd);
            _mm_storeu_si128(state.as_mut_ptr().add(4).cast::<__m128i>(), out_efgh);
        }
    }
}

#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    any(test, feature = "std", target_feature = "sha2"),
))]
mod hw {
    use core::arch::aarch64::{
        vaddq_u32, vld1q_u8, vld1q_u32, vreinterpretq_u32_u8, vrev32q_u8, vsha256h2q_u32,
        vsha256hq_u32, vsha256su0q_u32, vsha256su1q_u32, vst1q_u32,
    };

    use super::{BLOCK_BYTES, K};

    #[cfg(all(feature = "std", not(target_feature = "sha2")))]
    #[inline(always)]
    pub(super) fn has_aarch64_sha2() -> bool {
        use core::sync::atomic::{AtomicU8, Ordering};

        // 0 = uninitialized, 1 = unavailable, 2 = available.
        static SUPPORTED: AtomicU8 = AtomicU8::new(0);
        let cached = SUPPORTED.load(Ordering::Relaxed);
        if cached != 0 {
            return cached == 2;
        }
        detect_aarch64_sha2(&SUPPORTED)
    }

    #[cfg(all(feature = "std", not(target_feature = "sha2")))]
    #[cold]
    #[inline(never)]
    fn detect_aarch64_sha2(slot: &core::sync::atomic::AtomicU8) -> bool {
        let on = std::arch::is_aarch64_feature_detected!("sha2");
        slot.store(
            if on { 2 } else { 1 },
            core::sync::atomic::Ordering::Relaxed,
        );
        on
    }

    /// Compresses all complete 64-byte blocks in `data` into `state` using ARMv8 SHA2.
    ///
    /// # Safety
    ///
    /// The caller must ensure the current CPU supports the `sha2` target feature.
    #[allow(unsafe_code)]
    #[target_feature(enable = "sha2")]
    pub(super) unsafe fn compress_blocks_aarch64_sha2(state: &mut [u32; 8], data: &[u8]) {
        if data.len() < BLOCK_BYTES {
            return;
        }

        // SAFETY: Caller guarantees `sha2` (plus baseline `neon`). `state` holds 8 4-byte-aligned
        // `u32` words (32 bytes), `K` holds 64 4-byte-aligned `u32` words (256 bytes, read at
        // offsets `0, 4, ..., 60` in 4-word chunks), and each `block` from `chunks_exact(64)`
        // holds 64 readable bytes loaded via byte-aligned `vld1q_u8`.
        unsafe {
            let k_ptr = K.as_ptr();
            let mut abcd = vld1q_u32(state.as_ptr());
            let mut efgh = vld1q_u32(state.as_ptr().add(4));

            macro_rules! rounds4 {
                ($s:expr, $k_off:expr) => {{
                    let wk = vaddq_u32($s, vld1q_u32(k_ptr.add($k_off)));
                    let prev_abcd = abcd;
                    abcd = vsha256hq_u32(abcd, efgh, wk);
                    efgh = vsha256h2q_u32(efgh, prev_abcd, wk);
                }};
            }

            macro_rules! schedule {
                ($s0:expr, $s1:expr, $s2:expr, $s3:expr) => {
                    vsha256su1q_u32(vsha256su0q_u32($s0, $s1), $s2, $s3)
                };
            }

            for block in data.chunks_exact(BLOCK_BYTES) {
                let ptr = block.as_ptr();
                let abcd_save = abcd;
                let efgh_save = efgh;

                let mut s0 = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(ptr)));
                let mut s1 = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(ptr.add(16))));
                let mut s2 = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(ptr.add(32))));
                let mut s3 = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(ptr.add(48))));

                rounds4!(s0, 0);
                rounds4!(s1, 4);
                rounds4!(s2, 8);
                rounds4!(s3, 12);

                let mut i = 16;
                while i < 64 {
                    let next = schedule!(s0, s1, s2, s3);
                    s0 = s1;
                    s1 = s2;
                    s2 = s3;
                    s3 = next;
                    rounds4!(s3, i);
                    i += 4;
                }

                abcd = vaddq_u32(abcd, abcd_save);
                efgh = vaddq_u32(efgh, efgh_save);
            }

            vst1q_u32(state.as_mut_ptr(), abcd);
            vst1q_u32(state.as_mut_ptr().add(4), efgh);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BLOCK_BYTES, DIGEST_BYTES, H0, PAD_THRESHOLD, Sha256, compress_blocks_scalar, sha256,
    };

    fn sha256_scalar(data: &[u8]) -> [u8; DIGEST_BYTES] {
        let mut state = H0;
        let full_len = data.len() - (data.len() % BLOCK_BYTES);
        compress_blocks_scalar(&mut state, &data[..full_len]);

        let mut block = [0u8; BLOCK_BYTES];
        let rem = &data[full_len..];
        block[..rem.len()].copy_from_slice(rem);
        let mut len = rem.len();
        block[len] = 0x80;
        len += 1;
        if len > PAD_THRESHOLD {
            compress_blocks_scalar(&mut state, &block);
            block.fill(0);
        }
        let bit_len = (data.len() as u64).wrapping_mul(8);
        block[PAD_THRESHOLD..BLOCK_BYTES].copy_from_slice(&bit_len.to_be_bytes());
        compress_blocks_scalar(&mut state, &block);

        let mut out = [0u8; DIGEST_BYTES];
        for (word, slot) in state.iter().zip(out.chunks_exact_mut(4)) {
            slot.copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn hex_digest(digest: &[u8; 32]) -> std::string::String {
        std::string::String::from(
            core::str::from_utf8(&crate::ct::hex_lower_32(digest)).expect("hex digest is ASCII"),
        )
    }

    #[cfg(any(
        all(target_arch = "x86_64", target_endian = "little"),
        all(target_arch = "aarch64", target_endian = "little"),
    ))]
    fn assert_hw_matches_scalar(hw_compress: impl Fn(&mut [u32; 8], &[u8])) {
        let mut buf = [0u8; 65 * BLOCK_BYTES + 16];
        for (i, byte) in buf.iter_mut().enumerate() {
            *byte = ((i * 131 + 17) ^ (i >> 3)) as u8;
        }
        let custom_iv = [
            0x0123_4567,
            0x89ab_cdef,
            0xfedc_ba98,
            0x7654_3210,
            0x1357_9bdf,
            0x2468_ace0,
            0xdead_beef,
            0xcafe_babe,
        ];
        for &iv in &[H0, custom_iv] {
            for &blocks in &[0usize, 1, 2, 3, 4, 5, 16, 65] {
                for offset in 0..16 {
                    let slice = &buf[offset..offset + blocks * BLOCK_BYTES];
                    let mut got = iv;
                    let mut want = iv;
                    hw_compress(&mut got, slice);
                    compress_blocks_scalar(&mut want, slice);
                    assert_eq!(got, want, "blocks={blocks} offset={offset}");
                }
            }
        }
    }

    #[cfg(all(target_arch = "x86_64", target_endian = "little"))]
    #[test]
    fn x86_sha_ni_matches_scalar() {
        if !(std::arch::is_x86_feature_detected!("sha")
            && std::arch::is_x86_feature_detected!("sse4.1")
            && std::arch::is_x86_feature_detected!("ssse3"))
        {
            return;
        }
        assert_hw_matches_scalar(|state, data| {
            #[allow(unsafe_code)]
            // SAFETY: Runtime check above verified `sha`, `sse4.1`, and `ssse3`.
            unsafe {
                super::hw::compress_blocks_x86_sha_ni(state, data);
            }
        });
    }

    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    #[test]
    fn aarch64_sha2_matches_scalar() {
        if !std::arch::is_aarch64_feature_detected!("sha2") {
            return;
        }
        assert_hw_matches_scalar(|state, data| {
            #[allow(unsafe_code)]
            // SAFETY: Runtime check above verified `sha2`.
            unsafe {
                super::hw::compress_blocks_aarch64_sha2(state, data);
            }
        });
    }

    #[test]
    fn nist_fips_180_4_vectors() {
        let cases: &[(&[u8], &str)] = &[
            (
                b"",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
        ];
        for &(input, want) in cases {
            let got = sha256(input);
            assert_eq!(got, sha256_scalar(input));
            assert_eq!(hex_digest(&got), want);
        }

        let million = std::vec![b'a'; 1_000_000];
        let want_million = "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0";
        assert_eq!(hex_digest(&sha256(&million)), want_million);

        // Unaligned million-byte streaming with mixed partial + multi-block chunks.
        let mut padded = std::vec![0xffu8; 1_000_003];
        padded[3..].fill(b'a');
        let unaligned = &padded[3..];
        let mut h = Sha256::new();
        h.update(&unaligned[..17]);
        h.update(&unaligned[17..500_001]);
        h.update(&unaligned[500_001..]);
        assert_eq!(hex_digest(&h.finalize()), want_million);
    }

    #[test]
    fn matches_scalar_across_lengths_and_unaligned_streaming() {
        let mut buf = [0u8; 1024 + 17];
        for (i, byte) in buf.iter_mut().enumerate() {
            *byte = ((i * 73 + 29) & 0xff) as u8;
        }

        for len in 0..=1024 {
            let off = len % 17;
            let input = &buf[off..off + len];
            let expected = sha256_scalar(input);
            assert_eq!(sha256(input), expected, "one-shot len={len} off={off}");

            let mut h = Sha256::new();
            let split1 = len / 5;
            let split2 = split1 + (len - split1) / 3;
            h.update(&input[..split1]);
            h.update(b"");
            h.update(&input[split1..split2]);
            h.update(&input[split2..]);
            assert_eq!(h.finalize(), expected, "split len={len} off={off}");
        }

        let input = &buf[3..1027];
        let expected = sha256_scalar(input);
        for step in [
            1, 2, 3, 7, 15, 16, 17, 31, 63, 64, 65, 127, 128, 129, 191, 192, 193, 255, 256, 257,
            512, 1024,
        ] {
            let mut h = Sha256::new();
            for chunk in input.chunks(step) {
                h.update(chunk);
            }
            assert_eq!(h.finalize(), expected, "unaligned stream step={step}");
        }
    }
}
