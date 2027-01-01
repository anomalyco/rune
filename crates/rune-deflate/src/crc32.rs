//! IEEE 802.3 CRC-32 (`0xEDB8_8320`) using a compile-time slicing-by-16 lookup table (16 KiB).

const POLY: u32 = 0xEDB8_8320;

// Single shared 16 KiB slicing-by-16 table so inlined/cross-CGU callers do not duplicate it.
static CRC_TABLES: [[u32; 256]; 16] = {
    let mut tables = [[0u32; 256]; 16];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ POLY } else { c >> 1 };
            bit += 1;
        }
        tables[0][i] = c;
        i += 1;
    }
    let mut t = 1usize;
    while t < 16 {
        let mut i = 0usize;
        while i < 256 {
            let prev = tables[t - 1][i];
            tables[t][i] = (prev >> 8) ^ tables[0][(prev & 0xff) as usize];
            i += 1;
        }
        t += 1;
    }
    tables
};

/// Incremental IEEE 802.3 CRC-32 hasher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    /// Creates a new CRC-32 hasher initialized for an empty input.
    #[inline]
    pub const fn new() -> Self {
        Self { state: !0u32 }
    }

    /// Resumes a CRC-32 hasher from a previously finalized checksum.
    #[inline]
    pub const fn from_checksum(checksum: u32) -> Self {
        Self { state: !checksum }
    }

    /// Resets the hasher back to the initial empty state.
    #[inline]
    pub fn reset(&mut self) {
        self.state = !0u32;
    }

    /// Feeds `bytes` into the running CRC-32 checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        let mut crc = self.state;
        let (chunks, mut remainder) = bytes.as_chunks::<16>();
        for chunk in chunks {
            let lo =
                (crc ^ u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])).to_le_bytes();
            let a = (CRC_TABLES[15][usize::from(lo[0])] ^ CRC_TABLES[14][usize::from(lo[1])])
                ^ (CRC_TABLES[13][usize::from(lo[2])] ^ CRC_TABLES[12][usize::from(lo[3])]);
            let b = (CRC_TABLES[11][usize::from(chunk[4])] ^ CRC_TABLES[10][usize::from(chunk[5])])
                ^ (CRC_TABLES[9][usize::from(chunk[6])] ^ CRC_TABLES[8][usize::from(chunk[7])]);
            let c = (CRC_TABLES[7][usize::from(chunk[8])] ^ CRC_TABLES[6][usize::from(chunk[9])])
                ^ (CRC_TABLES[5][usize::from(chunk[10])] ^ CRC_TABLES[4][usize::from(chunk[11])]);
            let d = (CRC_TABLES[3][usize::from(chunk[12])] ^ CRC_TABLES[2][usize::from(chunk[13])])
                ^ (CRC_TABLES[1][usize::from(chunk[14])] ^ CRC_TABLES[0][usize::from(chunk[15])]);
            crc = a ^ (b ^ (c ^ d));
        }
        if let Some((head, tail)) = remainder.split_first_chunk::<8>() {
            let lo = (crc ^ u32::from_le_bytes([head[0], head[1], head[2], head[3]])).to_le_bytes();
            let a = (CRC_TABLES[7][usize::from(lo[0])] ^ CRC_TABLES[6][usize::from(lo[1])])
                ^ (CRC_TABLES[5][usize::from(lo[2])] ^ CRC_TABLES[4][usize::from(lo[3])]);
            let b = (CRC_TABLES[3][usize::from(head[4])] ^ CRC_TABLES[2][usize::from(head[5])])
                ^ (CRC_TABLES[1][usize::from(head[6])] ^ CRC_TABLES[0][usize::from(head[7])]);
            crc = a ^ b;
            remainder = tail;
        }
        for &b in remainder {
            crc = (crc >> 8) ^ CRC_TABLES[0][((crc ^ u32::from(b)) & 0xff) as usize];
        }
        self.state = crc;
    }

    /// Returns the current CRC-32 checksum without consuming the hasher.
    #[inline]
    pub const fn checksum(&self) -> u32 {
        !self.state
    }

    /// Finalizes and returns the IEEE 802.3 CRC-32 checksum.
    #[inline]
    pub const fn finalize(self) -> u32 {
        !self.state
    }

    /// Appends the checksum `other_crc` of a contiguous `other_len`-byte suffix to this hasher.
    #[inline]
    pub fn combine(&mut self, other_crc: u32, other_len: u64) {
        self.state = !crc32_combine(!self.state, other_crc, other_len);
    }
}

/// Computes the IEEE 802.3 CRC-32 checksum of `bytes`.
#[inline]
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut hasher = Crc32::new();
    hasher.update(bytes);
    hasher.finalize()
}

/// Combines two CRC-32 checksums in `O(log len2)` time such that
/// `crc32_combine(crc32(a), crc32(b), b.len() as u64) == crc32(&[a, b].concat())`.
pub fn crc32_combine(mut crc1: u32, crc2: u32, mut len2: u64) -> u32 {
    if len2 == 0 {
        return crc1 ^ crc2;
    }
    let mut odd = [0u32; 32];
    odd[0] = POLY;
    let mut row = 1u32;
    for slot in &mut odd[1..] {
        *slot = row;
        row <<= 1;
    }
    let mut even = gf2_matrix_square(&odd);
    odd = gf2_matrix_square(&even);

    loop {
        even = gf2_matrix_square(&odd);
        if len2 & 1 != 0 {
            crc1 = gf2_matrix_times(&even, crc1);
        }
        len2 >>= 1;
        if len2 == 0 {
            break;
        }
        odd = gf2_matrix_square(&even);
        if len2 & 1 != 0 {
            crc1 = gf2_matrix_times(&odd, crc1);
        }
        len2 >>= 1;
        if len2 == 0 {
            break;
        }
    }
    crc1 ^ crc2
}

#[inline]
fn gf2_matrix_times(mat: &[u32; 32], mut vec: u32) -> u32 {
    let mut sum = 0u32;
    let mut i = 0usize;
    while vec != 0 {
        if vec & 1 != 0 {
            sum ^= mat[i];
        }
        vec >>= 1;
        i += 1;
    }
    sum
}

#[inline]
fn gf2_matrix_square(mat: &[u32; 32]) -> [u32; 32] {
    let mut out = [0u32; 32];
    for i in 0..32 {
        out[i] = gf2_matrix_times(mat, mat[i]);
    }
    out
}