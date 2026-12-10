//! Explicit state machine for normal active staging ring retention hysteresis.
//!
//! During burst uploads (`> ACTIVE_SMALL_FLUSH_BYTES` per flush), the normal ring retains up to
//! `KEEP_BYTES` (2 MiB) across `KEEP_CHUNKS` (8) chunks so recurring 1-2 MiB uploads allocate
//! nothing. After `ACTIVE_SMALL_FLUSHES` (12) consecutive small flushes (`<= 128 KiB` staged
//! per flush), or on an explicit trim (`TrimAll` / `SoftTrim`), retention tightens to
//! `ACTIVE_SMALL_KEEP_BYTES` (256 KiB, `2 × 128 KiB` double-buffered chunks) with per-chunk cap
//! `SMALL_ACTIVE_CHUNK_MAX` (128 KiB), dropping burst-sized chunks while keeping `IDLE_KEEP_BYTES`
//! (128 KiB) for idle `trim_oversized()` / rest calls.

use crate::{CHUNK, Chunk, IDLE_KEEP_BYTES, KEEP_BYTES, KEEP_CHUNK_MAX, KEEP_CHUNKS};

/// Per-flush staged upload threshold considered a small active frame (128 KiB).
pub(crate) const ACTIVE_SMALL_FLUSH_BYTES: u64 = CHUNK;
/// Consecutive small flushes before tightening normal-ring retention from `KEEP_BYTES` (2 MiB)
/// down to `ACTIVE_SMALL_KEEP_BYTES` (256 KiB), matching `OVERSIZED_IDLE_FLUSHES` (12) so
/// intermittent 1-2 MiB uploads every 5 flushes stay warm with zero reallocations.
pub(crate) const ACTIVE_SMALL_FLUSHES: u32 = 12;
/// Retained normal-ring byte ceiling during sustained small active frames (256 KiB = 2 × 128 KiB).
pub(crate) const ACTIVE_SMALL_KEEP_BYTES: u64 = 256 << 10;
/// Maximum single-chunk size eligible to recycle in `SmallActive` (128 KiB).
pub(crate) const SMALL_ACTIVE_CHUNK_MAX: u64 = CHUNK;

const _: () = assert!(ACTIVE_SMALL_FLUSHES >= 2);
const _: () = assert!(SMALL_ACTIVE_CHUNK_MAX == ACTIVE_SMALL_FLUSH_BYTES);
const _: () = assert!(IDLE_KEEP_BYTES <= ACTIVE_SMALL_KEEP_BYTES);
const _: () = assert!(SMALL_ACTIVE_CHUNK_MAX <= ACTIVE_SMALL_KEEP_BYTES);
const _: () = assert!(ACTIVE_SMALL_KEEP_BYTES <= KEEP_BYTES);
const _: () = assert!(KEEP_CHUNK_MAX <= KEEP_BYTES);

/// Active retention mode of the normal (`<= KEEP_CHUNK_MAX`) staging ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// Recent flush exceeded `ACTIVE_SMALL_FLUSH_BYTES`; retain up to `KEEP_BYTES` (2 MiB).
    #[default]
    Burst,
    /// Counting consecutive small flushes (`<= ACTIVE_SMALL_FLUSH_BYTES`) before tightening.
    QuietCounting { small_flushes: u32 },
    /// Sustained small active frames (`>= ACTIVE_SMALL_FLUSHES` consecutive small flushes) or
    /// post-trim; retain at most `ACTIVE_SMALL_KEEP_BYTES` (256 KiB) of chunks `<= SMALL_ACTIVE_CHUNK_MAX`
    /// (128 KiB), preferring smallest chunks first.
    SmallActive,
}

impl State {
    /// Current total byte retention ceiling for normal free chunks.
    pub(crate) fn keep_bytes(self) -> u64 {
        match self {
            Self::Burst | Self::QuietCounting { .. } => KEEP_BYTES,
            Self::SmallActive => ACTIVE_SMALL_KEEP_BYTES,
        }
    }

    /// Maximum single-chunk size eligible for reuse in this state.
    pub(crate) fn keep_chunk_max(self) -> u64 {
        match self {
            Self::Burst | Self::QuietCounting { .. } => KEEP_CHUNK_MAX,
            Self::SmallActive => SMALL_ACTIVE_CHUNK_MAX,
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
    /// A flush/submit encoded `uploaded_bytes` of staged writes (excluding alignment padding).
    Flush { uploaded_bytes: u64 },
    /// Full trim (`Staging::trim`): reset to `SmallActive` and invalidate in-flight burst returns.
    TrimAll,
    /// Soft/idle trim (`Staging::trim_oversized`): transition to `SmallActive` and invalidate
    /// in-flight burst (`> SMALL_ACTIVE_CHUNK_MAX`) returns so they drop instead of recycling.
    SoftTrim,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Tighten retained normal free chunks down to `ACTIVE_SMALL_KEEP_BYTES` (256 KiB) /
    /// `SMALL_ACTIVE_CHUNK_MAX` (128 KiB) and invalidate in-flight burst returns.
    TrimToSmallActive,
    /// Invalidate in-flight burst (`> SMALL_ACTIVE_CHUNK_MAX`) returns so they drop on completion.
    InvalidateBurstReturns,
}

/// Pure transition function for normal active staging ring retention.
pub(crate) fn step(state: &mut State, event: Event) -> Option<Effect> {
    match (*state, event) {
        (_, Event::LargeWrite) => {
            *state = State::Burst;
            None
        }
        (_, Event::TrimAll) => {
            *state = State::SmallActive;
            Some(Effect::InvalidateBurstReturns)
        }
        (State::Burst | State::QuietCounting { .. }, Event::SoftTrim) => {
            *state = State::SmallActive;
            Some(Effect::InvalidateBurstReturns)
        }
        (State::SmallActive, Event::SoftTrim) => None,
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

/// Inserts a returned normal (`<= KEEP_CHUNK_MAX`) chunk into `free`, enforcing `KEEP_CHUNKS`,
/// `state.keep_chunk_max()`, and `state.keep_bytes()`.
///
/// In `Burst` / `QuietCounting` states, evicts the smallest existing chunks so returning 1-2 MiB
/// chunks displace stale 128 KiB chunks. In `SmallActive` state (`ACTIVE_SMALL_KEEP_BYTES` /
/// `SMALL_ACTIVE_CHUNK_MAX`), rejects `> 128 KiB` burst chunks and prefers retaining smaller
/// chunks so late returns never evict warm small chunks.
pub(crate) fn insert_free(free: &mut Vec<Chunk>, chunk: Chunk, state: State, retired: &mut Vec<Chunk>) {
    let size = chunk.buffer.size();
    let keep_bytes = state.keep_bytes();
    if size > state.keep_chunk_max() || size > keep_bytes {
        retired.push(chunk);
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
            if largest <= size {
                break;
            }
            idx
        } else {
            free.iter()
                .enumerate()
                .min_by_key(|(_, c)| c.buffer.size())
                .map_or(0, |(i, _)| i)
        };
        let dead = free.swap_remove(evict);
        kept -= dead.buffer.size();
        retired.push(dead);
    }
    if free.len() < KEEP_CHUNKS && kept + size <= keep_bytes {
        free.push(chunk);
    } else {
        retired.push(chunk);
    }
}

/// Trims `free` to at most `max_chunks` chunks and `max_bytes` total bytes,
/// retaining the smallest chunks first for typical next-frame uploads.
pub(crate) fn trim_free(free: &mut Vec<Chunk>, max_chunks: usize, max_bytes: u64, retired: &mut Vec<Chunk>) {
    if free.len() <= max_chunks
        && free.iter().map(|c| c.buffer.size()).sum::<u64>() <= max_bytes
    {
        return;
    }
    free.sort_unstable_by_key(|c| c.buffer.size());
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
    retired.extend(free.drain(keep_len..));
}

/// Trims `free` and marks losing `active` normal chunks non-recyclable so the combined set of
/// retained `free` + returning `active` chunks fits within `KEEP_CHUNKS` / `keep_bytes` with
/// every kept chunk `<= keep_chunk_max`, keeping the smallest chunks first (never evicting a warm
/// smaller chunk in `free` to reserve budget for a strictly larger chunk in `active`; ties favor
/// `active` so redundant stale `free` chunks drop immediately).
pub(crate) fn trim_active_free(
    free: &mut Vec<Chunk>,
    active: &mut [Chunk],
    keep_bytes: u64,
    keep_chunk_max: u64,
    retired: &mut Vec<Chunk>,
) {
    free.sort_unstable_by_key(|c| c.buffer.size());
    let mut active_order: Vec<(u64, usize)> = Vec::with_capacity(active.len());
    for (i, c) in active.iter_mut().enumerate() {
        let size = c.buffer.size();
        if !c.recyclable || size > KEEP_CHUNK_MAX {
            continue;
        }
        if size <= keep_chunk_max && size <= keep_bytes {
            active_order.push((size, i));
        } else {
            c.recyclable = false;
        }
    }
    active_order.sort_unstable();

    let (mut fi, mut ai) = (0usize, 0usize);
    let (mut kept_chunks, mut kept_bytes) = (0usize, 0u64);
    while kept_chunks < KEEP_CHUNKS && (fi < free.len() || ai < active_order.len()) {
        let take_active = match (free.get(fi), active_order.get(ai)) {
            (Some(fc), Some(&(asize, _))) => asize <= fc.buffer.size(),
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (None, None) => break,
        };
        if take_active {
            let (asize, _) = active_order[ai];
            if kept_bytes + asize > keep_bytes {
                break;
            }
            kept_chunks += 1;
            kept_bytes += asize;
            ai += 1;
        } else {
            let fsize = free[fi].buffer.size();
            if fsize > keep_chunk_max || kept_bytes + fsize > keep_bytes {
                break;
            }
            kept_chunks += 1;
            kept_bytes += fsize;
            fi += 1;
        }
    }
    retired.extend(free.drain(fi..));
    for &(_, idx) in &active_order[ai..] {
        active[idx].recyclable = false;
    }
}

#[cfg(test)]
#[path = "ring_tests.rs"]
mod tests;
