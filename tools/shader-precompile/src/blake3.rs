//! Pure-Rust single-pass BLAKE3 digest (32-byte output as 64 lowercase hex characters).
//!
//! Matches `rune_core::blake3::hash` and `crates/rune-render/src/precompiled_check.rs`
//! byte-for-byte without pulling a C/ASM toolchain into the standalone offline precompiler.

pub fn blake3_hex(input: &[u8]) -> String {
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
    const MSG_PERMUTATION: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];
    const CHUNK_START: u32 = 1 << 0;
    const CHUNK_END: u32 = 1 << 1;
    const PARENT: u32 = 1 << 2;
    const ROOT: u32 = 1 << 3;
    const BLOCK_LEN: usize = 64;
    const CHUNK_LEN: usize = 1024;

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

    fn compress(cv: &[u32; 8], words: &[u32; 16], counter: u64, block_len: u32, flags: u32) -> [u32; 8] {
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
        let mut m = *words;
        for r in 0..7 {
            g(&mut s, 0, 4, 8, 12, m[0], m[1]);
            g(&mut s, 1, 5, 9, 13, m[2], m[3]);
            g(&mut s, 2, 6, 10, 14, m[4], m[5]);
            g(&mut s, 3, 7, 11, 15, m[6], m[7]);
            g(&mut s, 0, 5, 10, 15, m[8], m[9]);
            g(&mut s, 1, 6, 11, 12, m[10], m[11]);
            g(&mut s, 2, 7, 8, 13, m[12], m[13]);
            g(&mut s, 3, 4, 9, 14, m[14], m[15]);
            if r < 6 {
                let mut next = [0u32; 16];
                for i in 0..16 {
                    next[i] = m[MSG_PERMUTATION[i]];
                }
                m = next;
            }
        }
        let mut out = [0u32; 8];
        for i in 0..8 {
            out[i] = s[i] ^ s[i + 8];
        }
        out
    }

    fn hash_chunk(chunk: &[u8], counter: u64, is_root: bool) -> [u32; 8] {
        let mut cv = IV;
        let mut pos = 0;
        loop {
            let end = (pos + BLOCK_LEN).min(chunk.len());
            let mut block = [0u8; BLOCK_LEN];
            block[..end - pos].copy_from_slice(&chunk[pos..end]);
            let mut words = [0u32; 16];
            for (i, w) in words.iter_mut().enumerate() {
                let off = i * 4;
                *w = u32::from_le_bytes([block[off], block[off + 1], block[off + 2], block[off + 3]]);
            }
            let is_last = end == chunk.len();
            let mut flags = if pos == 0 { CHUNK_START } else { 0 };
            if is_last {
                flags |= CHUNK_END | if is_root { ROOT } else { 0 };
            }
            cv = compress(&cv, &words, counter, (end - pos) as u32, flags);
            if is_last {
                return cv;
            }
            pos = end;
        }
    }

    fn parent_cv(left: &[u32; 8], right: &[u32; 8], is_root: bool) -> [u32; 8] {
        let mut words = [0u32; 16];
        words[..8].copy_from_slice(left);
        words[8..].copy_from_slice(right);
        compress(&IV, &words, 0, BLOCK_LEN as u32, PARENT | if is_root { ROOT } else { 0 })
    }

    let root = if input.len() <= CHUNK_LEN {
        hash_chunk(input, 0, true)
    } else {
        let mut stack: Vec<[u32; 8]> = Vec::with_capacity(54);
        let n_chunks = input.len().div_ceil(CHUNK_LEN);
        let mut final_cv = IV;
        for (idx, chunk) in input.chunks(CHUNK_LEN).enumerate() {
            let mut cv = hash_chunk(chunk, idx as u64, false);
            if idx + 1 < n_chunks {
                let mut total = (idx + 1) as u64;
                while (total & 1) == 0 {
                    if let Some(left) = stack.pop() {
                        cv = parent_cv(&left, &cv, false);
                    }
                    total >>= 1;
                }
                stack.push(cv);
            } else {
                while let Some(left) = stack.pop() {
                    cv = parent_cv(&left, &cv, stack.is_empty());
                }
                final_cv = cv;
            }
        }
        final_cv
    };

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for word in root {
        for byte in word.to_le_bytes() {
            hex.push(HEX[(byte >> 4) as usize] as char);
            hex.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    hex
}