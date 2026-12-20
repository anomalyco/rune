//! RFC 1950 Adler-32 checksum with deferred modulo reduction (`NMAX = 5552`).

const MOD_ADLER: u32 = 65_521;
/// Largest `n` such that `255 * n * (n + 1) / 2 + (n + 1) * (MOD_ADLER - 1) <= u32::MAX`.
const NMAX: usize = 5_552;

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
        for block in bytes.chunks(NMAX) {
            let (chunks, remainder) = block.as_chunks::<16>();
            for c in chunks {
                // Closed-form 16-byte update removes the serial `b += a` dependency chain so LLVM
                // can widen and sum each chunk in parallel. Starting from `a, b <= 65_520`, over
                // `NMAX = 5_552` bytes `a <= 1_481_280` and `b <= 4_294_690_200 < u32::MAX`.
                let sum = u32::from(c[0])
                    + u32::from(c[1])
                    + u32::from(c[2])
                    + u32::from(c[3])
                    + u32::from(c[4])
                    + u32::from(c[5])
                    + u32::from(c[6])
                    + u32::from(c[7])
                    + u32::from(c[8])
                    + u32::from(c[9])
                    + u32::from(c[10])
                    + u32::from(c[11])
                    + u32::from(c[12])
                    + u32::from(c[13])
                    + u32::from(c[14])
                    + u32::from(c[15]);
                let wsum = 16 * u32::from(c[0])
                    + 15 * u32::from(c[1])
                    + 14 * u32::from(c[2])
                    + 13 * u32::from(c[3])
                    + 12 * u32::from(c[4])
                    + 11 * u32::from(c[5])
                    + 10 * u32::from(c[6])
                    + 9 * u32::from(c[7])
                    + 8 * u32::from(c[8])
                    + 7 * u32::from(c[9])
                    + 6 * u32::from(c[10])
                    + 5 * u32::from(c[11])
                    + 4 * u32::from(c[12])
                    + 3 * u32::from(c[13])
                    + 2 * u32::from(c[14])
                    + u32::from(c[15]);
                b += 16 * a + wsum;
                a += sum;
            }
            for &byte in remainder {
                a += u32::from(byte);
                b += a;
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