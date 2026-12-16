//! Exact `XXH64` streaming and one-shot checksum (used by RFC 8878 `Content_Checksum`).

const PRIME1: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const PRIME3: u64 = 0x1656_67B1_9E37_79F9;
const PRIME4: u64 = 0x85EB_CA77_C2B2_AE63;
const PRIME5: u64 = 0x27D4_EB2F_1656_67C5;

#[inline]
const fn round(acc: u64, lane: u64) -> u64 {
    acc.wrapping_add(lane.wrapping_mul(PRIME2))
        .rotate_left(31)
        .wrapping_mul(PRIME1)
}

#[inline]
const fn merge_round(acc: u64, val: u64) -> u64 {
    (acc ^ round(0, val))
        .wrapping_mul(PRIME1)
        .wrapping_add(PRIME4)
}

#[inline]
const fn merge_lanes(v1: u64, v2: u64, v3: u64, v4: u64) -> u64 {
    let h = v1
        .rotate_left(1)
        .wrapping_add(v2.rotate_left(7))
        .wrapping_add(v3.rotate_left(12))
        .wrapping_add(v4.rotate_left(18));
    let h = merge_round(h, v1);
    let h = merge_round(h, v2);
    let h = merge_round(h, v3);
    merge_round(h, v4)
}

#[inline]
fn read_u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

#[inline]
fn read_u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[inline]
fn finalize_tail(mut h: u64, mut rem: &[u8]) -> u64 {
    while rem.len() >= 8 {
        let k1 = round(0, read_u64_le(rem));
        h = (h ^ k1)
            .rotate_left(27)
            .wrapping_mul(PRIME1)
            .wrapping_add(PRIME4);
        rem = &rem[8..];
    }
    if rem.len() >= 4 {
        let k1 = u64::from(read_u32_le(rem)).wrapping_mul(PRIME1);
        h = (h ^ k1)
            .rotate_left(23)
            .wrapping_mul(PRIME2)
            .wrapping_add(PRIME3);
        rem = &rem[4..];
    }
    for &b in rem {
        h = (h ^ u64::from(b).wrapping_mul(PRIME5))
            .rotate_left(11)
            .wrapping_mul(PRIME1);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(PRIME2);
    h ^= h >> 29;
    h = h.wrapping_mul(PRIME3);
    h ^ (h >> 32)
}

/// Streaming `XXH64` hasher supporting arbitrary chunk boundaries.
#[derive(Clone, Copy, Debug)]
pub struct XxHash64 {
    seed: u64,
    total_len: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    v4: u64,
    mem: [u8; 32],
    mem_len: usize,
    large: bool,
}

impl XxHash64 {
    /// Creates a new `XXH64` hasher initialized with `seed` (RFC 8878 uses `0`).
    #[inline]
    pub const fn new(seed: u64) -> Self {
        Self {
            seed,
            total_len: 0,
            v1: seed.wrapping_add(PRIME1).wrapping_add(PRIME2),
            v2: seed.wrapping_add(PRIME2),
            v3: seed,
            v4: seed.wrapping_sub(PRIME1),
            mem: [0u8; 32],
            mem_len: 0,
            large: false,
        }
    }

    /// Resets the hasher back to its initial seed and empty state.
    #[inline]
    pub fn reset(&mut self) {
        *self = Self::new(self.seed);
    }

    #[inline]
    fn process_stripe(&mut self, stripe: &[u8]) {
        self.v1 = round(self.v1, read_u64_le(&stripe[0..8]));
        self.v2 = round(self.v2, read_u64_le(&stripe[8..16]));
        self.v3 = round(self.v3, read_u64_le(&stripe[16..24]));
        self.v4 = round(self.v4, read_u64_le(&stripe[24..32]));
        self.large = true;
    }

    /// Absorbs `data` into the running `XXH64` state.
    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.mem_len + data.len() < 32 {
            let end = self.mem_len + data.len();
            self.mem[self.mem_len..end].copy_from_slice(data);
            self.mem_len = end;
            return;
        }
        if self.mem_len > 0 {
            let fill = 32 - self.mem_len;
            self.mem[self.mem_len..32].copy_from_slice(&data[..fill]);
            let stripe = self.mem;
            self.process_stripe(&stripe);
            self.mem_len = 0;
            data = &data[fill..];
        }
        let mut chunks = data.chunks_exact(32);
        for chunk in chunks.by_ref() {
            self.process_stripe(chunk);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.mem[..rem.len()].copy_from_slice(rem);
            self.mem_len = rem.len();
        }
    }

    /// Returns the finalized 64-bit `XXH64` digest without consuming or mutating the hasher.
    #[inline]
    pub fn finish(&self) -> u64 {
        let base = if self.large {
            merge_lanes(self.v1, self.v2, self.v3, self.v4)
        } else {
            self.seed.wrapping_add(PRIME5)
        };
        finalize_tail(base.wrapping_add(self.total_len), &self.mem[..self.mem_len])
    }

    /// Returns the low 32 bits of [`Self::finish`], matching RFC 8878 `Content_Checksum`.
    #[inline]
    pub fn checksum(&self) -> u32 {
        self.finish() as u32
    }
}

impl Default for XxHash64 {
    #[inline]
    fn default() -> Self {
        Self::new(0)
    }
}

/// Computes the 64-bit `XXH64` digest of `data` with `seed` (RFC 8878 uses `0`).
pub fn xxhash64(data: &[u8], seed: u64) -> u64 {
    let mut chunks = data.chunks_exact(32);
    let base = if data.len() >= 32 {
        let mut v1 = seed.wrapping_add(PRIME1).wrapping_add(PRIME2);
        let mut v2 = seed.wrapping_add(PRIME2);
        let mut v3 = seed;
        let mut v4 = seed.wrapping_sub(PRIME1);
        for chunk in chunks.by_ref() {
            v1 = round(v1, read_u64_le(&chunk[0..8]));
            v2 = round(v2, read_u64_le(&chunk[8..16]));
            v3 = round(v3, read_u64_le(&chunk[16..24]));
            v4 = round(v4, read_u64_le(&chunk[24..32]));
        }
        merge_lanes(v1, v2, v3, v4)
    } else {
        seed.wrapping_add(PRIME5)
    };
    finalize_tail(base.wrapping_add(data.len() as u64), chunks.remainder())
}
