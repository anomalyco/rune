//! Pure-Rust, `#![forbid(unsafe_code)]` BLAKE3 cryptographic hash implementation.
//!
//! Matches the BLAKE3 specification (256-bit default hashing mode) byte-for-byte across arbitrary
//! streaming inputs. Multi-chunk inputs (`> 4 KiB`) use explicitly unrolled, step-interleaved
//! 4-chunk word-transposed compression so LLVM auto-vectorizes across chunks on NEON/SSE2/SIMD128
//! without `unsafe`, and native inputs `>= 1 MiB` hash non-root 4-chunk stripes on scoped threads.

#![forbid(unsafe_code)]

use std::fmt;
use std::ops::Deref;

#[cfg(not(target_arch = "wasm32"))]
mod parallel;

/// Length of a BLAKE3 digest in bytes (256 bits).
pub const OUT_LEN: usize = 32;

const BLOCK_LEN: usize = 64;
const CHUNK_LEN: usize = 1024;
const BATCH_LEN: usize = 4 * CHUNK_LEN;


const CHUNK_START: u32 = 1 << 0;
const CHUNK_END: u32 = 1 << 1;
const PARENT: u32 = 1 << 2;
const ROOT: u32 = 1 << 3;

const IV: [u32; 8] = [
    0x6A09_E667,
    0xBB67_AE85,
    0x3C6E_F372,
    0xA54F_F53A,
    0x510E_527F,
    0x9B05_688C,
    0x1F83_D9AB,
    0x5BE0_CD19,
];

const MSG_SCHEDULE: [[usize; 16]; 7] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8],
    [3, 4, 10, 12, 13, 2, 7, 14, 6, 5, 9, 0, 11, 15, 8, 1],
    [10, 7, 12, 9, 14, 3, 13, 15, 4, 0, 11, 2, 5, 8, 1, 6],
    [12, 13, 9, 11, 15, 10, 14, 8, 7, 2, 5, 3, 0, 1, 6, 4],
    [9, 14, 11, 5, 8, 12, 15, 1, 13, 3, 0, 10, 2, 6, 4, 7],
    [11, 15, 5, 0, 1, 9, 8, 6, 14, 10, 2, 12, 3, 4, 7, 13],
];

/// Stack-allocated 64-character lowercase hexadecimal BLAKE3 digest.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HexString([u8; 64]);

impl HexString {
    /// Returns the digest as a 64-character lowercase ASCII hex `&str`.
    #[inline]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("BLAKE3 hex digits are valid ASCII")
    }

    /// Returns the raw 64 ASCII hex bytes.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Deref for HexString {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for HexString {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<[u8]> for HexString {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Display for HexString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for HexString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl PartialEq<str> for HexString {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for HexString {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for HexString {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

/// A 256-bit BLAKE3 hash digest.
#[derive(Clone, Copy, Eq)]
pub struct Hash([u8; OUT_LEN]);

impl std::hash::Hash for Hash {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write(&self.0);
    }
}

impl PartialEq for Hash {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        let mut diff = 0u8;
        for (a, b) in self.0.iter().zip(other.0.iter()) {
            diff |= a ^ b;
        }
        core::hint::black_box(diff) == 0
    }
}

impl Hash {
    /// Constructs a [`Hash`] from raw digest bytes.
    #[inline]
    pub const fn from_bytes(bytes: [u8; OUT_LEN]) -> Self {
        Self(bytes)
    }

    /// Returns the raw 32-byte digest.
    #[inline]
    pub const fn as_bytes(&self) -> &[u8; OUT_LEN] {
        &self.0
    }

    /// Encodes the digest as a 64-character lowercase hexadecimal [`HexString`].
    pub fn to_hex(&self) -> HexString {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = [0u8; 64];
        for (i, &byte) in self.0.iter().enumerate() {
            out[i * 2] = HEX[(byte >> 4) as usize];
            out[i * 2 + 1] = HEX[(byte & 0x0f) as usize];
        }
        HexString(out)
    }

    fn from_words(words: [u32; 8]) -> Self {
        let mut out = [0u8; OUT_LEN];
        for (i, word) in words.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        Self(out)
    }
}

impl AsRef<[u8]> for Hash {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<[u8; OUT_LEN]> for Hash {
    #[inline]
    fn from(bytes: [u8; OUT_LEN]) -> Self {
        Self(bytes)
    }
}

impl From<Hash> for [u8; OUT_LEN] {
    #[inline]
    fn from(hash: Hash) -> Self {
        hash.0
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_hex().as_str())
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash(\"{}\")", self.to_hex())
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn g(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, mx: u32, my: u32) {
    s[a] = s[a].wrapping_add(s[b]).wrapping_add(mx);
    s[d] = (s[d] ^ s[a]).rotate_right(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_right(12);
    s[a] = s[a].wrapping_add(s[b]).wrapping_add(my);
    s[d] = (s[d] ^ s[a]).rotate_right(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_right(7);
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn round(s: &mut [u32; 16], words: &[u32; 16], sched: [usize; 16]) {
    g(s, 0, 4, 8, 12, words[sched[0]], words[sched[1]]);
    g(s, 1, 5, 9, 13, words[sched[2]], words[sched[3]]);
    g(s, 2, 6, 10, 14, words[sched[4]], words[sched[5]]);
    g(s, 3, 7, 11, 15, words[sched[6]], words[sched[7]]);
    g(s, 0, 5, 10, 15, words[sched[8]], words[sched[9]]);
    g(s, 1, 6, 11, 12, words[sched[10]], words[sched[11]]);
    g(s, 2, 7, 8, 13, words[sched[12]], words[sched[13]]);
    g(s, 3, 4, 9, 14, words[sched[14]], words[sched[15]]);
}

fn compress(
    cv: &[u32; 8],
    words: &[u32; 16],
    counter: u64,
    block_len: u32,
    flags: u32,
) -> [u32; 8] {
    let mut s = [
        cv[0],
        cv[1],
        cv[2],
        cv[3],
        cv[4],
        cv[5],
        cv[6],
        cv[7],
        IV[0],
        IV[1],
        IV[2],
        IV[3],
        counter as u32,
        (counter >> 32) as u32,
        block_len,
        flags,
    ];
    round(&mut s, words, MSG_SCHEDULE[0]);
    round(&mut s, words, MSG_SCHEDULE[1]);
    round(&mut s, words, MSG_SCHEDULE[2]);
    round(&mut s, words, MSG_SCHEDULE[3]);
    round(&mut s, words, MSG_SCHEDULE[4]);
    round(&mut s, words, MSG_SCHEDULE[5]);
    round(&mut s, words, MSG_SCHEDULE[6]);
    let mut out = [0u32; 8];
    for i in 0..8 {
        out[i] = s[i] ^ s[i + 8];
    }
    out
}

#[repr(align(16))]
#[derive(Clone, Copy)]
struct U32x4([u32; 4]);

#[inline(always)]
fn add4(a: U32x4, b: U32x4) -> U32x4 {
    U32x4([
        a.0[0].wrapping_add(b.0[0]),
        a.0[1].wrapping_add(b.0[1]),
        a.0[2].wrapping_add(b.0[2]),
        a.0[3].wrapping_add(b.0[3]),
    ])
}

#[inline(always)]
fn xor4(a: U32x4, b: U32x4) -> U32x4 {
    U32x4([a.0[0] ^ b.0[0], a.0[1] ^ b.0[1], a.0[2] ^ b.0[2], a.0[3] ^ b.0[3]])
}

#[inline(always)]
fn xor_rot4<const R: u32>(a: U32x4, b: U32x4) -> U32x4 {
    U32x4([
        (a.0[0] ^ b.0[0]).rotate_right(R),
        (a.0[1] ^ b.0[1]).rotate_right(R),
        (a.0[2] ^ b.0[2]).rotate_right(R),
        (a.0[3] ^ b.0[3]).rotate_right(R),
    ])
}

/// Runs four disjoint 4-lane quarter-rounds interleaved by operation so 4-wide NEON/SSE2/SIMD128
/// pipelines execute independent vector ops back-to-back without lane-interleaved loops.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn g4_step(
    s: &mut [U32x4; 16],
    q0: (usize, usize, usize, usize),
    q1: (usize, usize, usize, usize),
    q2: (usize, usize, usize, usize),
    q3: (usize, usize, usize, usize),
    mx: [U32x4; 8],
) {
    s[q0.0] = add4(add4(s[q0.0], s[q0.1]), mx[0]);
    s[q1.0] = add4(add4(s[q1.0], s[q1.1]), mx[2]);
    s[q2.0] = add4(add4(s[q2.0], s[q2.1]), mx[4]);
    s[q3.0] = add4(add4(s[q3.0], s[q3.1]), mx[6]);
    s[q0.3] = xor_rot4::<16>(s[q0.3], s[q0.0]);
    s[q1.3] = xor_rot4::<16>(s[q1.3], s[q1.0]);
    s[q2.3] = xor_rot4::<16>(s[q2.3], s[q2.0]);
    s[q3.3] = xor_rot4::<16>(s[q3.3], s[q3.0]);
    s[q0.2] = add4(s[q0.2], s[q0.3]);
    s[q1.2] = add4(s[q1.2], s[q1.3]);
    s[q2.2] = add4(s[q2.2], s[q2.3]);
    s[q3.2] = add4(s[q3.2], s[q3.3]);
    s[q0.1] = xor_rot4::<12>(s[q0.1], s[q0.2]);
    s[q1.1] = xor_rot4::<12>(s[q1.1], s[q1.2]);
    s[q2.1] = xor_rot4::<12>(s[q2.1], s[q2.2]);
    s[q3.1] = xor_rot4::<12>(s[q3.1], s[q3.2]);
    s[q0.0] = add4(add4(s[q0.0], s[q0.1]), mx[1]);
    s[q1.0] = add4(add4(s[q1.0], s[q1.1]), mx[3]);
    s[q2.0] = add4(add4(s[q2.0], s[q2.1]), mx[5]);
    s[q3.0] = add4(add4(s[q3.0], s[q3.1]), mx[7]);
    s[q0.3] = xor_rot4::<8>(s[q0.3], s[q0.0]);
    s[q1.3] = xor_rot4::<8>(s[q1.3], s[q1.0]);
    s[q2.3] = xor_rot4::<8>(s[q2.3], s[q2.0]);
    s[q3.3] = xor_rot4::<8>(s[q3.3], s[q3.0]);
    s[q0.2] = add4(s[q0.2], s[q0.3]);
    s[q1.2] = add4(s[q1.2], s[q1.3]);
    s[q2.2] = add4(s[q2.2], s[q2.3]);
    s[q3.2] = add4(s[q3.2], s[q3.3]);
    s[q0.1] = xor_rot4::<7>(s[q0.1], s[q0.2]);
    s[q1.1] = xor_rot4::<7>(s[q1.1], s[q1.2]);
    s[q2.1] = xor_rot4::<7>(s[q2.1], s[q2.2]);
    s[q3.1] = xor_rot4::<7>(s[q3.1], s[q3.2]);
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn round4(s: &mut [U32x4; 16], m: &[U32x4; 16], sched: [usize; 16]) {
    g4_step(
        s, (0, 4, 8, 12), (1, 5, 9, 13), (2, 6, 10, 14), (3, 7, 11, 15),
        [m[sched[0]], m[sched[1]], m[sched[2]], m[sched[3]], m[sched[4]], m[sched[5]], m[sched[6]], m[sched[7]]],
    );
    g4_step(
        s, (0, 5, 10, 15), (1, 6, 11, 12), (2, 7, 8, 13), (3, 4, 9, 14),
        [m[sched[8]], m[sched[9]], m[sched[10]], m[sched[11]], m[sched[12]], m[sched[13]], m[sched[14]], m[sched[15]]],
    );
}

/// Compresses four full 1024-byte non-root chunks in parallel using aligned 4-lane word-transposed
/// state and explicitly unrolled rounds so LLVM keeps `m` and `s` vectorized without `unsafe`.
fn compress_4_chunks(chunks: &[u8; BATCH_LEN], base_counter: u64) -> [[u32; 8]; 4] {
    let mut cv: [U32x4; 8] = std::array::from_fn(|i| U32x4([IV[i]; 4]));
    let counter_lo = U32x4([
        base_counter as u32,
        base_counter.wrapping_add(1) as u32,
        base_counter.wrapping_add(2) as u32,
        base_counter.wrapping_add(3) as u32,
    ]);
    let counter_hi = U32x4([
        (base_counter >> 32) as u32,
        (base_counter.wrapping_add(1) >> 32) as u32,
        (base_counter.wrapping_add(2) >> 32) as u32,
        (base_counter.wrapping_add(3) >> 32) as u32,
    ]);
    let (c0, rest) = chunks.split_at(CHUNK_LEN);
    let (c1, rest) = rest.split_at(CHUNK_LEN);
    let (c2, c3) = rest.split_at(CHUNK_LEN);
    let (b0s, b1s) = (c0.as_chunks::<BLOCK_LEN>().0, c1.as_chunks::<BLOCK_LEN>().0);
    let (b2s, b3s) = (c2.as_chunks::<BLOCK_LEN>().0, c3.as_chunks::<BLOCK_LEN>().0);

    for block_idx in 0..16 {
        let (w0, w1) = (b0s[block_idx].as_chunks::<4>().0, b1s[block_idx].as_chunks::<4>().0);
        let (w2, w3) = (b2s[block_idx].as_chunks::<4>().0, b3s[block_idx].as_chunks::<4>().0);
        let m: [U32x4; 16] = std::array::from_fn(|w| {
            U32x4([
                u32::from_le_bytes(w0[w]),
                u32::from_le_bytes(w1[w]),
                u32::from_le_bytes(w2[w]),
                u32::from_le_bytes(w3[w]),
            ])
        });
        let flags = if block_idx == 0 { CHUNK_START } else if block_idx == 15 { CHUNK_END } else { 0 };
        let mut s = [
            cv[0], cv[1], cv[2], cv[3], cv[4], cv[5], cv[6], cv[7],
            U32x4([IV[0]; 4]), U32x4([IV[1]; 4]), U32x4([IV[2]; 4]), U32x4([IV[3]; 4]),
            counter_lo, counter_hi, U32x4([BLOCK_LEN as u32; 4]), U32x4([flags; 4]),
        ];
        round4(&mut s, &m, MSG_SCHEDULE[0]);
        round4(&mut s, &m, MSG_SCHEDULE[1]);
        round4(&mut s, &m, MSG_SCHEDULE[2]);
        round4(&mut s, &m, MSG_SCHEDULE[3]);
        round4(&mut s, &m, MSG_SCHEDULE[4]);
        round4(&mut s, &m, MSG_SCHEDULE[5]);
        round4(&mut s, &m, MSG_SCHEDULE[6]);
        for i in 0..8 {
            cv[i] = xor4(s[i], s[i + 8]);
        }
    }

    std::array::from_fn(|lane| std::array::from_fn(|i| cv[i].0[lane]))
}

#[inline(always)]
fn words_from_block(block: &[u8; BLOCK_LEN]) -> [u32; 16] {
    let mut words = [0u32; 16];
    for (i, word) in words.iter_mut().enumerate() {
        let off = i * 4;
        *word = u32::from_le_bytes([block[off], block[off + 1], block[off + 2], block[off + 3]]);
    }
    words
}

fn hash_chunk(chunk: &[u8], counter: u64, is_root: bool) -> [u32; 8] {
    debug_assert!(chunk.len() <= CHUNK_LEN);
    let mut cv = IV;
    let mut pos = 0;
    loop {
        let end = (pos + BLOCK_LEN).min(chunk.len());
        let len = end - pos;
        let is_last = end == chunk.len();
        let mut flags = 0u32;
        if pos == 0 {
            flags |= CHUNK_START;
        }
        if is_last {
            flags |= CHUNK_END;
            if is_root {
                flags |= ROOT;
            }
        }
        let words = if len == BLOCK_LEN {
            let block: &[u8; BLOCK_LEN] = chunk[pos..end].try_into().expect("64-byte block");
            words_from_block(block)
        } else {
            let mut block = [0u8; BLOCK_LEN];
            block[..len].copy_from_slice(&chunk[pos..end]);
            words_from_block(&block)
        };
        cv = compress(&cv, &words, counter, len as u32, flags);
        if is_last {
            return cv;
        }
        pos = end;
    }
}

#[inline]
fn parent_cv(left: &[u32; 8], right: &[u32; 8], is_root: bool) -> [u32; 8] {
    let mut words = [0u32; 16];
    words[..8].copy_from_slice(left);
    words[8..].copy_from_slice(right);
    let flags = PARENT | if is_root { ROOT } else { 0 };
    compress(&IV, &words, 0, BLOCK_LEN as u32, flags)
}

#[derive(Clone)]
struct ChunkState {
    cv: [u32; 8],
    chunk_counter: u64,
    buf: [u8; BLOCK_LEN],
    buf_len: u8,
    blocks_compressed: u8,
}

impl ChunkState {
    fn new(chunk_counter: u64) -> Self {
        Self {
            cv: IV,
            chunk_counter,
            buf: [0u8; BLOCK_LEN],
            buf_len: 0,
            blocks_compressed: 0,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        BLOCK_LEN * usize::from(self.blocks_compressed) + usize::from(self.buf_len)
    }

    fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            if usize::from(self.buf_len) == BLOCK_LEN {
                let words = words_from_block(&self.buf);
                let flags = if self.blocks_compressed == 0 {
                    CHUNK_START
                } else {
                    0
                };
                self.cv = compress(
                    &self.cv,
                    &words,
                    self.chunk_counter,
                    BLOCK_LEN as u32,
                    flags,
                );
                self.blocks_compressed += 1;
                self.buf = [0u8; BLOCK_LEN];
                self.buf_len = 0;
            }
            if self.buf_len == 0 && input.len() > BLOCK_LEN {
                while input.len() > BLOCK_LEN {
                    let (raw, rest) = input.split_at(BLOCK_LEN);
                    let block: &[u8; BLOCK_LEN] = raw.try_into().expect("64-byte block");
                    let words = words_from_block(block);
                    let flags = if self.blocks_compressed == 0 {
                        CHUNK_START
                    } else {
                        0
                    };
                    self.cv = compress(
                        &self.cv,
                        &words,
                        self.chunk_counter,
                        BLOCK_LEN as u32,
                        flags,
                    );
                    self.blocks_compressed += 1;
                    input = rest;
                }
            }
            let cur = usize::from(self.buf_len);
            let want = BLOCK_LEN - cur;
            let take = want.min(input.len());
            self.buf[cur..cur + take].copy_from_slice(&input[..take]);
            self.buf_len = (cur + take) as u8;
            input = &input[take..];
        }
    }

    fn output(&self, is_root: bool) -> [u32; 8] {
        let len = usize::from(self.buf_len);
        let mut block = [0u8; BLOCK_LEN];
        block[..len].copy_from_slice(&self.buf[..len]);
        let words = words_from_block(&block);
        let mut flags = CHUNK_END;
        if self.blocks_compressed == 0 {
            flags |= CHUNK_START;
        }
        if is_root {
            flags |= ROOT;
        }
        compress(&self.cv, &words, self.chunk_counter, len as u32, flags)
    }
}

/// Incremental BLAKE3 hasher for streaming 256-bit digests.
#[derive(Clone)]
pub struct Hasher {
    chunk_state: ChunkState,
    cv_stack: [[u32; 8]; 54],
    cv_stack_len: u8,
}

impl Default for Hasher {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher {
    /// Creates a new default-mode BLAKE3 hasher.
    #[inline]
    pub fn new() -> Self {
        Self {
            chunk_state: ChunkState::new(0),
            cv_stack: [[0u32; 8]; 54],
            cv_stack_len: 0,
        }
    }

    /// Resets the hasher back to its initial empty state.
    pub fn reset(&mut self) -> &mut Self {
        self.chunk_state = ChunkState::new(0);
        self.cv_stack_len = 0;
        self
    }

    fn push_stack(&mut self, cv: [u32; 8]) {
        self.cv_stack[usize::from(self.cv_stack_len)] = cv;
        self.cv_stack_len += 1;
    }

    fn pop_stack(&mut self) -> [u32; 8] {
        self.cv_stack_len -= 1;
        self.cv_stack[usize::from(self.cv_stack_len)]
    }

    fn add_chunk_cv(&mut self, mut new_cv: [u32; 8], mut total_chunks: u64) {
        while (total_chunks & 1) == 0 {
            let left = self.pop_stack();
            new_cv = parent_cv(&left, &new_cv, false);
            total_chunks >>= 1;
        }
        self.push_stack(new_cv);
    }

    fn update_batches_serial(&mut self, data: &[u8]) {
        let mut base = self.chunk_state.chunk_counter;
        for batch in data.as_chunks::<BATCH_LEN>().0 {
            let cvs = compress_4_chunks(batch, base);
            for (k, cv) in cvs.into_iter().enumerate() {
                self.add_chunk_cv(cv, base + k as u64 + 1);
            }
            base += 4;
        }
        self.chunk_state.chunk_counter = base;
    }

    /// Feeds `input` bytes into the hasher.
    pub fn update(&mut self, mut input: &[u8]) -> &mut Self {
        while !input.is_empty() {
            if self.chunk_state.len() == CHUNK_LEN {
                let chunk_cv = self.chunk_state.output(false);
                let total_chunks = self.chunk_state.chunk_counter + 1;
                self.add_chunk_cv(chunk_cv, total_chunks);
                self.chunk_state = ChunkState::new(total_chunks);
            }
            if self.chunk_state.len() == 0 {
                if input.len() > BATCH_LEN {
                    let total_batches = (input.len() - 1) / BATCH_LEN;
                    let (batch_data, rest) = input.split_at(total_batches * BATCH_LEN);
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        let workers = parallel::workers(total_batches);
                        if workers > 1 {
                            self.update_batches_parallel(batch_data, total_batches, workers);
                        } else {
                            self.update_batches_serial(batch_data);
                        }
                    }
                    #[cfg(target_arch = "wasm32")]
                    self.update_batches_serial(batch_data);
                    input = rest;
                }
                if input.len() > CHUNK_LEN {
                    let mut base = self.chunk_state.chunk_counter;
                    while input.len() > CHUNK_LEN {
                        let (raw, rest) = input.split_at(CHUNK_LEN);
                        let cv = hash_chunk(raw, base, false);
                        self.add_chunk_cv(cv, base + 1);
                        base += 1;
                        input = rest;
                    }
                    self.chunk_state.chunk_counter = base;
                }
            }
            let want = CHUNK_LEN - self.chunk_state.len();
            let take = want.min(input.len());
            self.chunk_state.update(&input[..take]);
            input = &input[take..];
        }
        self
    }

    /// Computes the 256-bit digest of all bytes fed so far without mutating the hasher.
    pub fn finalize(&self) -> Hash {
        if self.cv_stack_len == 0 {
            return Hash::from_words(self.chunk_state.output(true));
        }
        let mut cv = self.chunk_state.output(false);
        let mut remaining = usize::from(self.cv_stack_len);
        while remaining > 0 {
            remaining -= 1;
            let left = &self.cv_stack[remaining];
            cv = parent_cv(left, &cv, remaining == 0);
        }
        Hash::from_words(cv)
    }
}

/// Computes the 256-bit BLAKE3 digest of `input` in one pass.
pub fn hash(input: &[u8]) -> Hash {
    if input.len() <= CHUNK_LEN {
        return Hash::from_words(hash_chunk(input, 0, true));
    }
    let mut hasher = Hasher::new();
    hasher.update(input);
    hasher.finalize()
}

#[cfg(test)]
#[path = "blake3_tests.rs"]
mod tests;
