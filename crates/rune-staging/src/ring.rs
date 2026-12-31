//! Explicit state machine for normal active staging ring retention hysteresis.
//!
//! During burst uploads (`> ACTIVE_SMALL_FLUSH_BYTES` per flush), the normal ring retains up to
//! `KEEP_BYTES` (2 MiB) across `KEEP_CHUNKS` (8) chunks so recurring 1-2 MiB uploads allocate
//! nothing. After `ACTIVE_SMALL_FLUSHES` (600) consecutive small flushes (`<= 512 KiB` staged
//! per flush, ~3.6 s at 165 Hz / 5 s at 120 Hz), or on an explicit trim (`TrimAll` / `SoftTrim`),
//! retention tightens to `ACTIVE_SMALL_KEEP_BYTES` (1.5 MiB, `3 × 512 KiB` triple-buffered chunks)
//! with per-chunk cap `SMALL_ACTIVE_CHUNK_MAX` (512 KiB), dropping `> 512 KiB` burst chunks while
//! keeping `IDLE_KEEP_BYTES` (128 KiB) for idle `trim_oversized()` / rest calls.

use crate::{CHUNK, Chunk, IDLE_KEEP_BYTES, KEEP_BYTES, KEEP_CHUNK_MAX, KEEP_CHUNKS};

/// Maximum single-chunk size eligible to recycle in `SmallActive` (512 KiB).
pub(crate) const SMALL_ACTIVE_CHUNK_MAX: u64 = 512 << 10;
/// Per-flush staged upload threshold considered a small active frame (512 KiB), matching
/// `SMALL_ACTIVE_CHUNK_MAX` so steady `<= 512 KiB` UI/streaming flushes stay resident in
/// `SmallActive` without entering `Burst` or churning kernel buffers.
pub(crate) const ACTIVE_SMALL_FLUSH_BYTES: u64 = SMALL_ACTIVE_CHUNK_MAX;
/// Consecutive `<= 512 KiB` flushes before tightening normal-ring retention from `KEEP_BYTES`
/// (2 MiB) down to `ACTIVE_SMALL_KEEP_BYTES` (1.5 MiB): ~3.6 s at 165 Hz (~5 s at 120 Hz, 10 s at
/// 60 Hz), avoiding `CreateCommittedResource`/`Release` thrash under periodic 4 Hz / 1 Hz ticks
/// while still reclaiming burst headroom during sustained quiet activity.
pub(crate) const ACTIVE_SMALL_FLUSHES: u32 = 600;
/// Retained normal-ring byte ceiling during sustained small active frames
/// (1,536 KiB = 1.5 MiB = `3 × 512 KiB`) so triple-buffered swap chains (`frameLatency = 2`,
/// two frames in flight while recording a third) keep three `512 KiB` chunks warm.
pub(crate) const ACTIVE_SMALL_KEEP_BYTES: u64 = 3 * SMALL_ACTIVE_CHUNK_MAX;
/// Minimum normal chunk size (`512 KiB`) whose promotion or return evicts obsolete smaller
/// (`128 KiB` / `256 KiB`) stepping-stone free chunks so the ring converges to `1–3` chunks.
pub(crate) const CONSOLIDATE_MIN_CHUNK_BYTES: u64 = SMALL_ACTIVE_CHUNK_MAX;
/// Maximum retained normal chunks during recurring multi-image bursts (`State::Heavy`).
pub(crate) const HEAVY_KEEP_CHUNKS: usize = 16;
/// Maximum retained normal-ring bytes during recurring multi-image bursts (`State::Heavy`, 16 MiB).
pub(crate) const HEAVY_KEEP_BYTES: u64 = 16 << 20;
/// Consecutive lighter flushes before stepping `State::Heavy` back down to `State::Burst`
/// (~1 s at 120 Hz, 2 s at 60 Hz) and trimming back to `KEEP_BYTES` / `KEEP_CHUNKS`.
pub(crate) const HEAVY_IDLE_FLUSHES: u32 = 120;

const _: () = assert!(ACTIVE_SMALL_FLUSHES >= 2);
const _: () = assert!(HEAVY_IDLE_FLUSHES >= 2);
const _: () = assert!(KEEP_BYTES <= HEAVY_KEEP_BYTES);
const _: () = assert!(KEEP_CHUNKS <= HEAVY_KEEP_CHUNKS);
const _: () = assert!(SMALL_ACTIVE_CHUNK_MAX == ACTIVE_SMALL_FLUSH_BYTES);
const _: () = assert!(IDLE_KEEP_BYTES <= SMALL_ACTIVE_CHUNK_MAX);
const _: () = assert!(IDLE_KEEP_BYTES <= ACTIVE_SMALL_KEEP_BYTES);
const _: () = assert!(SMALL_ACTIVE_CHUNK_MAX <= ACTIVE_SMALL_KEEP_BYTES);
const _: () = assert!(ACTIVE_SMALL_KEEP_BYTES <= KEEP_BYTES);
const _: () = assert!(KEEP_CHUNK_MAX <= KEEP_BYTES);
const _: () = assert!(CHUNK <= IDLE_KEEP_BYTES);

/// Active retention mode of the normal (`<= KEEP_CHUNK_MAX`) staging ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// Recent flush above `ACTIVE_SMALL_FLUSH_BYTES` pushed active plus in-flight normal chunks
    /// past `KEEP_BYTES`; retain up to `HEAVY_KEEP_BYTES` (16 MiB) / `HEAVY_KEEP_CHUNKS` (16)
    /// while counting consecutive lighter flushes before returning to `Burst`.
    Heavy { light_flushes: u32 },
    /// Recent flush exceeded `ACTIVE_SMALL_FLUSH_BYTES`; retain up to `KEEP_BYTES` (2 MiB).
    #[default]
    Burst,
    /// Counting consecutive small flushes (`<= ACTIVE_SMALL_FLUSH_BYTES`) before tightening.
    QuietCounting { small_flushes: u32 },
    /// Sustained small active frames (`>= ACTIVE_SMALL_FLUSHES` consecutive small flushes) or
    /// post-trim; retain at most `ACTIVE_SMALL_KEEP_BYTES` (1.5 MiB) of chunks `<= SMALL_ACTIVE_CHUNK_MAX`
    /// (512 KiB), preferring smallest chunks first.
    SmallActive,
}

impl State {
    /// Current total byte retention ceiling for normal free chunks.
    pub(crate) fn keep_bytes(self) -> u64 {
        match self {
            Self::Heavy { .. } => HEAVY_KEEP_BYTES,
            Self::Burst | Self::QuietCounting { .. } => KEEP_BYTES,
            Self::SmallActive => ACTIVE_SMALL_KEEP_BYTES,
        }
    }

    /// Current chunk-count retention ceiling for normal free chunks.
    pub(crate) fn keep_chunks(self) -> usize {
        match self {
            Self::Heavy { .. } => HEAVY_KEEP_CHUNKS,
            Self::Burst | Self::QuietCounting { .. } | Self::SmallActive => KEEP_CHUNKS,
        }
    }

    /// Maximum single-chunk size eligible for reuse in this state.
    pub(crate) fn keep_chunk_max(self) -> u64 {
        match self {
            Self::Heavy { .. } | Self::Burst | Self::QuietCounting { .. } => KEEP_CHUNK_MAX,
            Self::SmallActive => SMALL_ACTIVE_CHUNK_MAX,
        }
    }

    /// Whether the ring is currently in `Heavy` burst retention and tracking lighter flushes.
    pub(crate) fn is_heavy(self) -> bool {
        matches!(self, Self::Heavy { .. })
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
    /// A flush/submit encoded `uploaded_bytes` of staged writes (excluding alignment padding),
    /// with `normal_live_bytes` equal to this flush's normal chunks plus in-flight normal chunks.
    Flush { uploaded_bytes: u64, normal_live_bytes: u64 },
    /// Full trim (`Staging::trim`): reset to `SmallActive` and invalidate in-flight `> IDLE_KEEP_BYTES` returns.
    TrimAll,
    /// Soft/idle trim (`Staging::trim_oversized`): transition to `SmallActive` and invalidate
    /// in-flight `> IDLE_KEEP_BYTES` returns so they drop instead of parking past idle rest.
    SoftTrim,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Trim retained normal free chunks from `Heavy` back down to `KEEP_BYTES` (2 MiB) / `KEEP_CHUNKS` (8).
    TrimToBurst,
    /// Tighten retained normal free chunks down to `ACTIVE_SMALL_KEEP_BYTES` (1.5 MiB) /
    /// `SMALL_ACTIVE_CHUNK_MAX` (512 KiB) and invalidate in-flight `> SMALL_ACTIVE_CHUNK_MAX` burst returns.
    TrimToSmallActive,
    /// Invalidate in-flight `> IDLE_KEEP_BYTES` (256 KiB–2 MiB) returns so they drop on completion.
    InvalidateAboveIdle,
}

/// Pure transition function for normal active staging ring retention.
pub(crate) fn step(state: &mut State, event: Event) -> Option<Effect> {
    match (*state, event) {
        (State::Heavy { .. }, Event::LargeWrite) => None,
        (_, Event::LargeWrite) => {
            *state = State::Burst;
            None
        }
        (_, Event::TrimAll | Event::SoftTrim) => {
            *state = State::SmallActive;
            Some(Effect::InvalidateAboveIdle)
        }
        (_, Event::Flush { uploaded_bytes, normal_live_bytes })
            if uploaded_bytes > ACTIVE_SMALL_FLUSH_BYTES && normal_live_bytes > KEEP_BYTES =>
        {
            *state = State::Heavy { light_flushes: 0 };
            None
        }
        (State::Heavy { light_flushes }, Event::Flush { .. }) => {
            let next = light_flushes + 1;
            if next >= HEAVY_IDLE_FLUSHES {
                *state = State::Burst;
                Some(Effect::TrimToBurst)
            } else {
                *state = State::Heavy { light_flushes: next };
                None
            }
        }
        (_, Event::Flush { uploaded_bytes, .. }) if uploaded_bytes > ACTIVE_SMALL_FLUSH_BYTES => {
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

/// Evicts excess stepping-stone free chunks strictly smaller than
/// [`CONSOLIDATE_MIN_CHUNK_BYTES`] (`< 512 KiB`, i.e. `128/256 KiB`) into `retired`,
/// preserving at most `max_small` (`0` or `1`) smallest companion chunk so alternating mixed
/// frames (`[512 KiB, 4 KiB]` / `[512 KiB]`) avoid per-frame allocations while still converging
/// to `1–3` chunks.
pub(crate) fn consolidate_small_chunks(
    free: &mut Vec<Chunk>,
    retired: &mut Vec<Chunk>,
    max_small: usize,
) -> usize {
    let keep_idx = if max_small > 0 {
        free.iter()
            .enumerate()
            .filter(|(_, c)| c.buffer.size() < CONSOLIDATE_MIN_CHUNK_BYTES)
            .min_by_key(|(_, c)| c.buffer.size())
            .map(|(i, _)| i)
    } else {
        None
    };
    let mut evicted = 0usize;
    let mut i = free.len();
    while i > 0 {
        i -= 1;
        if free[i].buffer.size() < CONSOLIDATE_MIN_CHUNK_BYTES && Some(i) != keep_idx {
            retired.push(free.swap_remove(i));
            evicted += 1;
        }
    }
    evicted
}

/// Inserts a returned normal (`<= KEEP_CHUNK_MAX`) chunk into `free`, enforcing `KEEP_CHUNKS`,
/// `state.keep_chunk_max()`, and `state.keep_bytes()`.
///
/// When accepting a `>= CONSOLIDATE_MIN_CHUNK_BYTES` (`>= 512 KiB`) chunk, consolidates obsolete
/// `128/256 KiB` stepping-stone chunks (preserving at most one smallest companion chunk when this
/// is the sole `>= 512 KiB` chunk, and evicting all small chunks once two `>= 512 KiB` chunks are
/// resident) so the ring converges to `1–3` chunks without churning on alternating mixed frames.
/// In `SmallActive` state (`ACTIVE_SMALL_KEEP_BYTES` / `SMALL_ACTIVE_CHUNK_MAX`), rejects
/// `> 512 KiB` burst chunks up front before any eviction and evicts larger existing chunks when a
/// smaller chunk returns.
pub(crate) fn insert_free(free: &mut Vec<Chunk>, chunk: Chunk, state: State, retired: &mut Vec<Chunk>) {
    let size = chunk.buffer.size();
    let keep_bytes = state.keep_bytes();
    let keep_chunks = state.keep_chunks();
    if size > state.keep_chunk_max() || size > keep_bytes {
        retired.push(chunk);
        return;
    }
    if size >= CONSOLIDATE_MIN_CHUNK_BYTES {
        let has_large = free.iter().any(|c| c.buffer.size() >= CONSOLIDATE_MIN_CHUNK_BYTES);
        consolidate_small_chunks(free, retired, usize::from(!has_large));
    }
    let mut kept: u64 = free.iter().map(|c| c.buffer.size()).sum();
    if (free.len() >= keep_chunks || kept + size > keep_bytes)
        && free.iter().all(|c| c.buffer.size() == size)
    {
        retired.push(chunk);
        return;
    }
    let prefer_smallest = state.prefer_smallest();
    while !free.is_empty() && (free.len() >= keep_chunks || kept + size > keep_bytes) {
        let evict = if prefer_smallest {
            let max = free.iter().enumerate().max_by_key(|(_, c)| c.buffer.size());
            if let Some((idx, c)) = max && c.buffer.size() > size {
                idx
            } else {
                free.iter()
                    .enumerate()
                    .min_by_key(|(_, c)| c.buffer.size())
                    .map_or(0, |(i, _)| i)
            }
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
    if free.len() < keep_chunks && kept + size <= keep_bytes {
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
    rune_core::sort::small_sort_unstable_by(free, |a, b| a.buffer.size() < b.buffer.size());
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
    rune_core::sort::small_sort_unstable_by(free, |a, b| a.buffer.size() < b.buffer.size());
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
    rune_core::sort::small_sort_unstable_by(&mut active_order, |a, b| a < b);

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
#[path = "ring_heavy_tests.rs"]
mod heavy_tests;
#[cfg(test)]
#[path = "ring_tests.rs"]
mod tests;
