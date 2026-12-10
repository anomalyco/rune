//! Explicit state machine for normal active staging ring retention hysteresis.
//!
//! During burst uploads (`> ACTIVE_SMALL_FLUSH_BYTES` per flush), the normal ring retains up to
//! `KEEP_BYTES` (2 MiB) across `KEEP_CHUNKS` (8) chunks so recurring 1-2 MiB uploads allocate
//! nothing. After `ACTIVE_SMALL_FLUSHES` (4) consecutive small flushes (`<= 128 KiB` uploaded
//! per flush), retention tightens to `ACTIVE_SMALL_KEEP_BYTES` (1 MiB), dropping excess burst
//! chunks while preserving smallest-fitting reuse and keeping `IDLE_KEEP_BYTES` (512 KiB) for
//! idle `trim_oversized()` / rest calls.

use crate::{CHUNK, Chunk, IDLE_KEEP_BYTES, KEEP_BYTES, KEEP_CHUNKS};

/// Per-flush upload threshold considered a small active frame (128 KiB).
pub(crate) const ACTIVE_SMALL_FLUSH_BYTES: u64 = CHUNK;
/// Consecutive small flushes before tightening normal-ring retention from `KEEP_BYTES` (2 MiB)
/// down to `ACTIVE_SMALL_KEEP_BYTES` (1 MiB).
pub(crate) const ACTIVE_SMALL_FLUSHES: u32 = 4;
/// Retained normal-ring byte ceiling during sustained small active frames (1 MiB).
pub(crate) const ACTIVE_SMALL_KEEP_BYTES: u64 = 1 << 20;

const _: () = assert!(ACTIVE_SMALL_FLUSHES >= 2);
const _: () = assert!(IDLE_KEEP_BYTES <= ACTIVE_SMALL_KEEP_BYTES);
const _: () = assert!(ACTIVE_SMALL_KEEP_BYTES <= KEEP_BYTES);

/// Active retention mode of the normal (`<= KEEP_CHUNK_MAX`) staging ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// Recent flush exceeded `ACTIVE_SMALL_FLUSH_BYTES`; retain up to `KEEP_BYTES` (2 MiB).
    #[default]
    Burst,
    /// Counting consecutive small flushes (`<= ACTIVE_SMALL_FLUSH_BYTES`) before tightening.
    QuietCounting { small_flushes: u32 },
    /// Sustained small active frames (`>= ACTIVE_SMALL_FLUSHES` consecutive small flushes);
    /// retain at most `ACTIVE_SMALL_KEEP_BYTES` (1 MiB), preferring smallest chunks first.
    SmallActive,
}

impl State {
    /// Current byte retention ceiling for normal free chunks.
    pub(crate) fn keep_bytes(self) -> u64 {
        match self {
            Self::Burst | Self::QuietCounting { .. } => KEEP_BYTES,
            Self::SmallActive => ACTIVE_SMALL_KEEP_BYTES,
        }
    }

    /// Whether returning chunks prefer keeping smaller chunks over displacing them with larger
    /// burst chunks.
    pub(crate) fn prefer_smallest(self) -> bool {
        matches!(self, Self::SmallActive)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// A write exceeding `ACTIVE_SMALL_FLUSH_BYTES` is being staged.
    LargeWrite,
    /// A flush/submit encoded `uploaded_bytes` across its active chunks.
    Flush { uploaded_bytes: u64 },
    /// Explicit trim (`Staging::trim` or `Staging::trim_oversized`).
    Trim,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Tighten retained normal free chunks down to `ACTIVE_SMALL_KEEP_BYTES` (1 MiB).
    TrimToSmallActive,
}

/// Pure transition function for normal active staging ring retention.
pub(crate) fn step(state: &mut State, event: Event) -> Option<Effect> {
    match (*state, event) {
        (_, Event::LargeWrite | Event::Trim) => {
            *state = State::Burst;
            None
        }
        (_, Event::Flush { uploaded_bytes }) if uploaded_bytes > ACTIVE_SMALL_FLUSH_BYTES => {
            *state = State::Burst;
            None
        }
        (State::Burst, Event::Flush { .. }) => {
            *state = State::QuietCounting { small_flushes: 1 };
            None
        }
        (State::QuietCounting { small_flushes }, Event::Flush { .. }) => {
            let next = small_flushes + 1;
            if next >= ACTIVE_SMALL_FLUSHES {
                *state = State::SmallActive;
                Some(Effect::TrimToSmallActive)
            } else {
                *state = State::QuietCounting { small_flushes: next };
                None
            }
        }
        (State::SmallActive, Event::Flush { .. }) => None,
    }
}

/// Inserts a returned normal (`<= KEEP_CHUNK_MAX`) chunk into `free`, enforcing `KEEP_CHUNKS`
/// and `state.keep_bytes()`.
///
/// In `Burst` / `QuietCounting` states, evicts the smallest existing chunks so returning 1-2 MiB
/// chunks displace stale 128 KiB chunks. In `SmallActive` state (`ACTIVE_SMALL_KEEP_BYTES`),
/// prefers retaining smaller chunks so late large chunks cannot evict warm small chunks.
pub(crate) fn insert_free(free: &mut Vec<Chunk>, chunk: Chunk, state: State) {
    let size = chunk.buffer.size();
    let keep_bytes = state.keep_bytes();
    if size > keep_bytes {
        return;
    }
    let mut kept: u64 = free.iter().map(|c| c.buffer.size()).sum();
    let prefer_smallest = state.prefer_smallest();
    while !free.is_empty() && (free.len() >= KEEP_CHUNKS || kept + size > keep_bytes) {
        let evict = if prefer_smallest {
            let (idx, largest) = free
                .iter()
                .enumerate()
                .max_by_key(|(_, c)| c.buffer.size())
                .map_or((0, 0), |(i, c)| (i, c.buffer.size()));
            if free.len() < KEEP_CHUNKS && largest <= size {
                break;
            }
            idx
        } else {
            free.iter()
                .enumerate()
                .min_by_key(|(_, c)| c.buffer.size())
                .map_or(0, |(i, _)| i)
        };
        kept -= free.remove(evict).buffer.size();
    }
    if free.len() < KEEP_CHUNKS && kept + size <= keep_bytes {
        free.push(chunk);
    }
}

/// Trims `free` to at most `max_chunks` chunks and `max_bytes` total bytes,
/// retaining the smallest chunks first for typical next-frame uploads.
pub(crate) fn trim_free(free: &mut Vec<Chunk>, max_chunks: usize, max_bytes: u64) {
    if free.len() <= max_chunks
        && free.iter().map(|c| c.buffer.size()).sum::<u64>() <= max_bytes
    {
        return;
    }
    free.sort_by_key(|c| c.buffer.size());
    let mut kept_bytes = 0u64;
    let mut keep_len = 0usize;
    for c in &*free {
        let size = c.buffer.size();
        if keep_len >= max_chunks || kept_bytes + size > max_bytes {
            break;
        }
        kept_bytes += size;
        keep_len += 1;
    }
    free.truncate(keep_len);
}

/// Trims `free` to `keep_bytes` / `KEEP_CHUNKS` after reserving space for recyclable normal
/// chunks currently in `active` that will return once this flush completes.
pub(crate) fn trim_active_free(free: &mut Vec<Chunk>, active: &[Chunk], keep_bytes: u64) {
    let (mut returning_chunks, mut returning_bytes) = (0usize, 0u64);
    for c in active {
        let size = c.buffer.size();
        if c.recyclable && size <= keep_bytes {
            returning_chunks += 1;
            returning_bytes = returning_bytes.saturating_add(size);
        }
    }
    trim_free(
        free,
        KEEP_CHUNKS.saturating_sub(returning_chunks),
        keep_bytes.saturating_sub(returning_bytes),
    );
}

#[cfg(test)]
#[path = "ring_tests.rs"]
mod tests;
