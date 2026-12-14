//! Self-contained `#![forbid(unsafe_code)]` BLAKE3 hasher for `rune-preview`.
//!
//! Kept internal so `rune-preview` stays free of workspace `rune-*` dependencies while producing
//! exact 256-bit BLAKE3 digests matching the bundle manifest format.

const BLOCK_LEN: usize = 64;
const CHUNK_LEN: usize = 1024;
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

#[inline(always)]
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
    for sched in &MSG_SCHEDULE {
        g(&mut s, 0, 4, 8, 12, words[sched[0]], words[sched[1]]);
        g(&mut s, 1, 5, 9, 13, words[sched[2]], words[sched[3]]);
        g(&mut s, 2, 6, 10, 14, words[sched[4]], words[sched[5]]);
        g(&mut s, 3, 7, 11, 15, words[sched[6]], words[sched[7]]);
        g(&mut s, 0, 5, 10, 15, words[sched[8]], words[sched[9]]);
        g(&mut s, 1, 6, 11, 12, words[sched[10]], words[sched[11]]);
        g(&mut s, 2, 7, 8, 13, words[sched[12]], words[sched[13]]);
        g(&mut s, 3, 4, 9, 14, words[sched[14]], words[sched[15]]);
    }
    let mut out = [0u32; 8];
    for i in 0..8 {
        out[i] = s[i] ^ s[i + 8];
    }
    out
}

fn words_from_block(block: &[u8; BLOCK_LEN]) -> [u32; 16] {
    let mut words = [0u32; 16];
    for (i, word) in words.iter_mut().enumerate() {
        let off = i * 4;
        *word = u32::from_le_bytes([block[off], block[off + 1], block[off + 2], block[off + 3]]);
    }
    words
}

fn parent_cv(left: &[u32; 8], right: &[u32; 8], is_root: bool) -> [u32; 8] {
    let mut words = [0u32; 16];
    words[..8].copy_from_slice(left);
    words[8..].copy_from_slice(right);
    compress(
        &IV,
        &words,
        0,
        BLOCK_LEN as u32,
        PARENT | if is_root { ROOT } else { 0 },
    )
}

fn words_to_hex(words: [u32; 8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for word in words {
        for byte in word.to_le_bytes() {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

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
            let cur = usize::from(self.buf_len);
            let take = (BLOCK_LEN - cur).min(input.len());
            self.buf[cur..cur + take].copy_from_slice(&input[..take]);
            self.buf_len = (cur + take) as u8;
            input = &input[take..];
        }
    }

    fn output(&self, is_root: bool) -> [u32; 8] {
        let len = usize::from(self.buf_len);
        let mut block = [0u8; BLOCK_LEN];
        block[..len].copy_from_slice(&self.buf[..len]);
        let mut flags = CHUNK_END;
        if self.blocks_compressed == 0 {
            flags |= CHUNK_START;
        }
        if is_root {
            flags |= ROOT;
        }
        compress(
            &self.cv,
            &words_from_block(&block),
            self.chunk_counter,
            len as u32,
            flags,
        )
    }
}

pub(crate) struct Hasher {
    chunk_state: ChunkState,
    cv_stack: [[u32; 8]; 54],
    cv_stack_len: u8,
}

impl Hasher {
    pub(crate) fn new() -> Self {
        Self {
            chunk_state: ChunkState::new(0),
            cv_stack: [[0u32; 8]; 54],
            cv_stack_len: 0,
        }
    }

    fn add_chunk_cv(&mut self, mut new_cv: [u32; 8], mut total_chunks: u64) {
        while (total_chunks & 1) == 0 {
            self.cv_stack_len -= 1;
            let left = self.cv_stack[usize::from(self.cv_stack_len)];
            new_cv = parent_cv(&left, &new_cv, false);
            total_chunks >>= 1;
        }
        self.cv_stack[usize::from(self.cv_stack_len)] = new_cv;
        self.cv_stack_len += 1;
    }

    pub(crate) fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            if self.chunk_state.len() == CHUNK_LEN {
                let cv = self.chunk_state.output(false);
                let total = self.chunk_state.chunk_counter + 1;
                self.add_chunk_cv(cv, total);
                self.chunk_state = ChunkState::new(total);
            }
            let take = (CHUNK_LEN - self.chunk_state.len()).min(input.len());
            self.chunk_state.update(&input[..take]);
            input = &input[take..];
        }
    }

    pub(crate) fn finalize_hex(&self) -> String {
        if self.cv_stack_len == 0 {
            return words_to_hex(self.chunk_state.output(true));
        }
        let mut cv = self.chunk_state.output(false);
        let mut remaining = usize::from(self.cv_stack_len);
        while remaining > 0 {
            remaining -= 1;
            cv = parent_cv(&self.cv_stack[remaining], &cv, remaining == 0);
        }
        words_to_hex(cv)
    }
}

pub(crate) fn hash_hex(input: &[u8]) -> String {
    let mut hasher = Hasher::new();
    hasher.update(input);
    hasher.finalize_hex()
}
