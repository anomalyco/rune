//! Scoped-thread parallel BLAKE3 hashing of non-root 4-chunk stripes on native targets.
//!
//! Inherits `#![forbid(unsafe_code)]` from `super`. Each worker compresses a contiguous range of
//! 4-chunk (`4 KiB`) batches starting at an arbitrary (not necessarily power-of-two-aligned) chunk
//! counter into a fixed-size [`SubtreeStack`] frontier, and the caller folds the frontiers left to
//! right into [`Hasher`]'s chaining-value stack for byte-identical BLAKE3 digests.

use std::sync::OnceLock;
use std::thread;

use super::{BATCH_LEN, Hasher, compress_4_chunks, parent_cv};

/// Minimum full-batch slice length (`1 MiB`) before spawning helper threads, keeping smaller
/// hashes strictly zero-spawn.
pub(super) const PARALLEL_MIN_BYTES: usize = 1024 * 1024;
/// Minimum 4-chunk batches (`384 KiB`) per participating thread so compression dominates launch.
const MIN_BATCHES_PER_WORKER: usize = 96;
/// Maximum threads (including the caller) participating in a single [`Hasher::update`].
pub(super) const MAX_PARALLEL_WORKERS: usize = 4;
/// Worst-case partial subtree frontier length for any contiguous chunk range `< 2^54` (`54 * 2`).
const MAX_SUBTREE_NODES: usize = 108;

/// Returns how many threads (including the caller) should hash `total_batches` 4-chunk batches.
pub(super) fn workers(total_batches: usize) -> usize {
    if total_batches < PARALLEL_MIN_BYTES / BATCH_LEN {
        return 1;
    }
    static CORES: OnceLock<usize> = OnceLock::new();
    let cores = *CORES.get_or_init(|| thread::available_parallelism().map_or(1, |n| n.get()));
    (total_batches / MIN_BATCHES_PER_WORKER).min(cores).clamp(1, MAX_PARALLEL_WORKERS)
}

/// Partial BLAKE3 subtree frontier produced by hashing a contiguous slice of non-root full chunks
/// starting at an arbitrary chunk counter.
struct SubtreeStack {
    cvs: [[u32; 8]; MAX_SUBTREE_NODES],
    heights: [u8; MAX_SUBTREE_NODES],
    len: u8,
}

impl SubtreeStack {
    fn new() -> Self {
        Self { cvs: [[0u32; 8]; MAX_SUBTREE_NODES], heights: [0u8; MAX_SUBTREE_NODES], len: 0 }
    }

    fn push_chunk(&mut self, mut cv: [u32; 8], mut total_chunks: u64) {
        let mut height = 0u8;
        while (total_chunks & 1) == 0 && self.len > 0 {
            let top = usize::from(self.len - 1);
            if self.heights[top] != height {
                break;
            }
            self.len -= 1;
            cv = parent_cv(&self.cvs[top], &cv, false);
            height += 1;
            total_chunks >>= 1;
        }
        let idx = usize::from(self.len);
        self.cvs[idx] = cv;
        self.heights[idx] = height;
        self.len += 1;
    }
}

fn hash_batch_stripe(data: &[u8], mut base_counter: u64) -> SubtreeStack {
    debug_assert_eq!(data.len() % BATCH_LEN, 0);
    let mut stack = SubtreeStack::new();
    for batch in data.as_chunks::<BATCH_LEN>().0 {
        let cvs = compress_4_chunks(batch, base_counter);
        for (k, cv) in cvs.into_iter().enumerate() {
            stack.push_chunk(cv, base_counter + k as u64 + 1);
        }
        base_counter += 4;
    }
    stack
}

impl Hasher {
    fn merge_subtree_stack(&mut self, stack: &SubtreeStack) {
        let mut total_chunks = self.chunk_state.chunk_counter;
        let len = usize::from(stack.len);
        for (&cv, &height) in stack.cvs[..len].iter().zip(&stack.heights[..len]) {
            let mut cur = cv;
            let mut h = u32::from(height);
            total_chunks += 1u64 << h;
            while ((total_chunks >> h) & 1) == 0 {
                let left = self.pop_stack();
                cur = parent_cv(&left, &cur, false);
                h += 1;
            }
            self.push_stack(cur);
        }
        self.chunk_state.chunk_counter = total_chunks;
    }

    pub(super) fn update_batches_parallel(&mut self, data: &[u8], total_batches: usize, workers: usize) {
        debug_assert!((2..=MAX_PARALLEL_WORKERS).contains(&workers));
        let (per, rem) = (total_batches / workers, total_batches % workers);
        let mut stripes: [(&[u8], u64); MAX_PARALLEL_WORKERS] = [(&[], 0); MAX_PARALLEL_WORKERS];
        let mut rest = data;
        let mut cursor = self.chunk_state.chunk_counter;
        for (i, slot) in stripes[..workers].iter_mut().enumerate() {
            let count = per + usize::from(i < rem);
            let (head, tail) = rest.split_at(count * BATCH_LEN);
            *slot = (head, cursor);
            rest = tail;
            cursor += (count as u64) * 4;
        }
        debug_assert!(rest.is_empty());

        let stacks = thread::scope(|scope| {
            let mut handles = [const { None }; MAX_PARALLEL_WORKERS - 1];
            for i in 1..workers {
                let (slice, start) = stripes[i];
                if let Ok(handle) = thread::Builder::new()
                    .name("rune-blake3".into())
                    .spawn_scoped(scope, move || hash_batch_stripe(slice, start))
                {
                    handles[i - 1] = Some(handle);
                }
            }
            let mut out = [const { None }; MAX_PARALLEL_WORKERS];
            out[0] = Some(hash_batch_stripe(stripes[0].0, stripes[0].1));
            // Degrade cleanly to inline execution if OS thread creation fails for any stripe.
            for i in 1..workers {
                if handles[i - 1].is_none() {
                    out[i] = Some(hash_batch_stripe(stripes[i].0, stripes[i].1));
                }
            }
            for i in 1..workers {
                if let Some(handle) = handles[i - 1].take() {
                    out[i] = Some(handle.join().expect("BLAKE3 worker thread panicked"));
                }
            }
            out
        });

        for stack in stacks[..workers].iter().flatten() {
            self.merge_subtree_stack(stack);
        }
    }
}
