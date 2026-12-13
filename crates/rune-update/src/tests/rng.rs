//! Deterministic PRNG (`SplitMix64`), env seed/iter hooks, 1-minimal delta debugging
//! (`shrink_trace`), and RAII temp directories for torture suites.

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Fast, deterministic 64-bit SplitMix64 PRNG.
#[derive(Clone, Debug)]
pub(crate) struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub(crate) const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline]
    pub(crate) fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    #[inline]
    pub(crate) fn next_usize(&mut self, bound: usize) -> usize {
        assert!(bound > 0);
        (self.next_u64() % (bound as u64)) as usize
    }

    #[inline]
    pub(crate) fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) != 0
    }

    #[allow(dead_code)]
    pub(crate) fn fill_bytes(&mut self, buf: &mut [u8]) {
        let mut chunks = buf.chunks_exact_mut(8);
        for chunk in &mut chunks {
            chunk.copy_from_slice(&self.next_u64().to_le_bytes());
        }
        let rem = chunks.into_remainder();
        if !rem.is_empty() {
            let tail = self.next_u64().to_le_bytes();
            rem.copy_from_slice(&tail[..rem.len()]);
        }
    }
}

/// Reads `RUNE_UPDATE_FUZZ_SEED` (decimal or `0x` hex), falling back to `default`.
pub(crate) fn fuzz_seed(default: u64) -> u64 {
    let Some(raw) = std::env::var_os("RUNE_UPDATE_FUZZ_SEED") else {
        return default;
    };
    let s = raw.to_string_lossy();
    let trimmed = s.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).unwrap_or(default)
    } else {
        trimmed.parse::<u64>().unwrap_or(default)
    }
}

/// Reads `RUNE_UPDATE_FUZZ_ITERS`, falling back to `default`.
pub(crate) fn fuzz_iters(default: usize) -> usize {
    let Some(raw) = std::env::var_os("RUNE_UPDATE_FUZZ_ITERS") else {
        return default;
    };
    raw.to_string_lossy()
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|&n| n > 0)
        .unwrap_or(default)
}

/// 1-minimal delta debugging (`ddmin`) that shrinks a failing event trace down to a minimal
/// subsequence where removing any single element stops triggering `fails`.
pub(crate) fn shrink_trace<T: Clone>(trace: &[T], mut fails: impl FnMut(&[T]) -> bool) -> Vec<T> {
    let mut cur = trace.to_vec();
    if cur.len() <= 1 || !fails(&cur) {
        return cur;
    }

    let mut n = 2usize;
    while cur.len() >= 2 {
        let chunks = n;
        let chunk_size = cur.len().div_ceil(chunks);
        let mut reduced = false;

        // First try keeping only one chunk.
        for i in 0..chunks {
            let start = i * chunk_size;
            if start >= cur.len() {
                break;
            }
            let end = (start + chunk_size).min(cur.len());
            let cand = cur[start..end].to_vec();
            if !cand.is_empty() && cand.len() < cur.len() && fails(&cand) {
                cur = cand;
                n = 2;
                reduced = true;
                break;
            }
        }
        if reduced {
            continue;
        }

        // Next try removing one chunk (complement).
        for i in 0..chunks {
            let start = i * chunk_size;
            if start >= cur.len() {
                break;
            }
            let end = (start + chunk_size).min(cur.len());
            let mut cand = Vec::with_capacity(cur.len() - (end - start));
            cand.extend_from_slice(&cur[..start]);
            cand.extend_from_slice(&cur[end..]);
            if !cand.is_empty() && fails(&cand) {
                cur = cand;
                n = (n - 1).max(2);
                reduced = true;
                break;
            }
        }
        if reduced {
            continue;
        }

        if n >= cur.len() {
            break;
        }
        n = (n * 2).min(cur.len());
    }

    // Final 1-element fixed-point pass guaranteeing strict 1-minimality.
    loop {
        let mut removed = false;
        for i in 0..cur.len() {
            if cur.len() <= 1 {
                break;
            }
            let mut cand = Vec::with_capacity(cur.len() - 1);
            cand.extend_from_slice(&cur[..i]);
            cand.extend_from_slice(&cur[i + 1..]);
            if fails(&cand) {
                cur = cand;
                removed = true;
                break;
            }
        }
        if !removed {
            break;
        }
    }

    cur
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Self-cleaning temporary directory under `std::env::temp_dir()`.
#[allow(dead_code)]
pub(crate) struct TempDir {
    path: PathBuf,
}

#[allow(dead_code)]
impl TempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("rune-upd-{prefix}-{pid}-{seq}"));
        fs::remove_dir_all(&path).ok();
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn join(&self, rel: &str) -> PathBuf {
        self.path.join(rel)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).ok();
    }
}

#[test]
fn shrink_trace_produces_one_minimal_witness() {
    let trace: Vec<u32> = (0..64).collect();
    let witness = shrink_trace(&trace, |seq| seq.contains(&7) && seq.contains(&42));
    assert_eq!(witness, vec![7, 42]);
}
