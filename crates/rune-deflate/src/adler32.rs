//! RFC 1950 Adler-32 checksum with deferred modulo reduction (`BLOCK_BYTES = 4096 <= NMAX`).

const MOD_ADLER: u32 = 65_521;
/// Deferred-reduction block size: `256` chunks of `16` bytes (`16` inner groups of `256` bytes).
///
/// Strictly below RFC 1950's `NMAX = 5_552`, an exact multiple of the `256`-byte inner group (so
/// full blocks execute zero tail chunks), and the largest `256`-byte multiple whose per-column
/// `a` sum fits in `u16` (`256 * 255 = 65_280 <= u16::MAX`), keeping the outer accumulators in
/// fewer SIMD registers (avoiding XMM spills on baseline x86_64 SSE2).
pub(crate) const BLOCK_BYTES: usize = 4_096;

/// Incremental RFC 1950 Adler-32 hasher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Adler32 {
    a: u32,
    b: u32,
}

impl Default for Adler32 {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Adler32 {
    /// Creates a new Adler-32 hasher initialized to `(a = 1, b = 0)`.
    #[inline]
    pub const fn new() -> Self {
        Self { a: 1, b: 0 }
    }

    /// Resumes an Adler-32 hasher from a previously finalized checksum.
    #[inline]
    pub const fn from_checksum(checksum: u32) -> Self {
        Self {
            a: (checksum & 0xffff) % MOD_ADLER,
            b: (checksum >> 16) % MOD_ADLER,
        }
    }

    /// Resets the hasher back to the initial empty state.
    #[inline]
    pub fn reset(&mut self) {
        self.a = 1;
        self.b = 0;
    }

    /// Feeds `bytes` into the running Adler-32 checksum.
    #[inline]
    pub fn update(&mut self, bytes: &[u8]) {
        let mut a = self.a;
        let mut b = self.b;
        for block in bytes.chunks(BLOCK_BYTES) {
            if block.len() >= 256 {
                // Accumulate 16 parallel byte columns across `block` (at most `256` chunks = `4_096`
                // bytes) so the inner loop has no cross-lane dependencies and auto-vectorizes across
                // SSE2/AVX2/NEON/WASM SIMD128.
                //
                // Inner groups of 16 chunks (256 bytes) accumulate in `u16`:
                //   max(a16[j]) = 16 * 255 = 4_080 <= u16::MAX
                //   max(b16[j]) = 255 * 16 * 15 / 2 = 30_600 <= u16::MAX
                // Outer accumulators hold up to `256` chunks (`BLOCK_BYTES = 4_096`):
                //   max(va[j]) = 256 * 255 = 65_280 <= u16::MAX
                //   max(vb[j]) = 255 * 256 * 255 / 2 = 8_323_200
                //   max(sum_b) = 16 * 8_323_200 = 133_171_200
                //   max(wsum)  = 136 * 65_280 = 8_878_080
                //   max(b_end) = 65_520 + 4_096 * 65_520 + 16 * 133_171_200 + 8_878_080
                //              = 2_408_052_720 < u32::MAX (4_294_967_295).
                let (chunks, remainder) = block.as_chunks::<16>();
                let (groups, tail_chunks) = chunks.as_chunks::<16>();
                let mut va = [0u16; 16];
                let mut vb = [0u32; 16];
                for group in groups {
                    let mut a16 = [0u16; 16];
                    let mut b16 = [0u16; 16];
                    for &c in group {
                        for j in 0..16 {
                            b16[j] = b16[j].wrapping_add(a16[j]);
                            a16[j] = a16[j].wrapping_add(u16::from(c[j]));
                        }
                    }
                    for j in 0..16 {
                        vb[j] = vb[j]
                            .wrapping_add((u32::from(va[j]) << 4).wrapping_add(u32::from(b16[j])));
                        va[j] = va[j].wrapping_add(a16[j]);
                    }
                }
                for &c in tail_chunks {
                    for j in 0..16 {
                        vb[j] = vb[j].wrapping_add(u32::from(va[j]));
                        va[j] = va[j].wrapping_add(u16::from(c[j]));
                    }
                }
                let mut sum_a = 0u32;
                let mut sum_b = 0u32;
                let mut wsum = 0u32;
                for j in 0..16 {
                    let vj = u32::from(va[j]);
                    sum_a += vj;
                    sum_b += vb[j];
                    wsum += (16 - j as u32) * vj;
                }
                b += 16 * (chunks.len() as u32) * a + 16 * sum_b + wsum;
                a += sum_a;
                for &byte in remainder {
                    a += u32::from(byte);
                    b += a;
                }
            } else {
                for &byte in block {
                    a += u32::from(byte);
                    b += a;
                }
            }
            a %= MOD_ADLER;
            b %= MOD_ADLER;
        }
        self.a = a;
        self.b = b;
    }

    /// Returns the current Adler-32 checksum without consuming the hasher.
    #[inline]
    pub const fn checksum(&self) -> u32 {
        (self.b << 16) | self.a
    }

    /// Finalizes and returns the RFC 1950 Adler-32 checksum.
    #[inline]
    pub const fn finalize(self) -> u32 {
        (self.b << 16) | self.a
    }
}

/// Computes the RFC 1950 Adler-32 checksum of `bytes`.
#[inline]
pub fn adler32(bytes: &[u8]) -> u32 {
    let mut hasher = Adler32::new();
    hasher.update(bytes);
    hasher.finalize()
}