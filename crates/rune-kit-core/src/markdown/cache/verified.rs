//! Bounded zero-copy verified-append streaming cache.
//!
//! Streaming callers that supply an authoritative [`StreamSourceKey`] (`(source_id, epoch, len)`)
//! bypass `O(N)` full-prefix `starts_with` comparisons and `O(N)` `Rc<str>` source copies on
//! append-only ticks while preserving 100% identical ASTs, source maps, `copy_source`, tables,
//! links, and nested lists across rewrites, truncations, late reference definitions, adaptive
//! reveal rewinds, interleaved tabs, and non-identity [`InputTransform`]s.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::rc::Rc;

use super::super::{Dialect, InputTransform, ParsedDoc};
#[cfg(test)]
use super::REPARSED_BLOCKS;
use super::key::CacheLookup;
use super::source::{CopySourceSnap, EpochBacking, StreamSourceKey};
use super::{
    CACHE, Cache, Chunks, Doc, ExtendPlan, MARKDOWN_GAUGE, Meta, Parsed, STREAMS, bytes, cached_in,
    code_tail, extend_eof_deep_tail_owned, extend_owned, parse_full, plan_extend, table_tail,
};
use crate::budget::{TouchedAt, now_wall, wall_stale};

/// Maximum hot verified streaming entries retained per cache (hard count ceiling).
pub(super) const MAX_VERIFIED_ENTRIES: usize = 16;

/// Commits an entry may stay unused before active sweeping drops it during sustained drawing.
const STALE_COMMITS: u64 = 1024;
/// Minimum commit advance between active stale-entry sweeps on `insert`.
const SWEEP_INTERVAL: u64 = 64;

/// Map key inside [`VerifiedCache`]: `(source_id, dialect, transform_id)`.
///
/// `epoch` and `len` live inside [`VerifiedEntry`] so verified appends update one slot in place
/// without allocating a fresh key or copying `0..len` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct VerifiedSlotKey {
    pub(super) source_id: u64,
    pub(super) dialect: Dialect,
    pub(super) transform_id: Option<(u64, u64)>,
}

/// Explicit resolution state machine classifying how an incoming `(src, key)` relates to the
/// cached verified slot for `(source_id, dialect, transform_id)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StreamResolution {
    /// `key.len != src.len()`: caller proof does not match the slice; bypass verified cache and
    /// fall back to exact content-compare / full parse without mutating cached slots.
    InvalidProof,
    /// No verified slot exists yet for `(source_id, dialect, transform_id)`.
    Miss,
    /// Same `(source_id, epoch)` and identical `len`: `O(1)` exact cache hit (0 prefix bytes
    /// compared, 0 source bytes hashed, 0 source bytes copied).
    ExactHit,
    /// Same `(source_id, epoch)` and strictly greater `len`: verified append-only growth; skip
    /// `starts_with`, hash and scan only `prev_len..src.len()`, and extend `Parsed` in place.
    VerifiedAppend { prev_len: usize },
    /// Different `epoch` (reconnect, middle rewrite, replacement, or reset): drop stale slot and
    /// fall back to exact content-compare / full parse.
    EpochMismatch,
    /// Same `epoch` with a shorter slice (`src.len() < cached.len`, e.g. adaptive-reveal rewind):
    /// fall back to exact content-compare / full parse without assuming prefix extension.
    ShorterPrefix,
}

/// Pure transition classifying an incoming `(key, src_len)` against the cached `(epoch, len)`.
#[inline]
pub(super) fn resolve_stream(existing: Option<(u64, usize)>, key: StreamSourceKey, src_len: usize) -> StreamResolution {
    if key.len != src_len {
        return StreamResolution::InvalidProof;
    }
    let Some((cached_epoch, cached_len)) = existing else {
        return StreamResolution::Miss;
    };
    if cached_epoch != key.epoch {
        return StreamResolution::EpochMismatch;
    }
    match src_len.cmp(&cached_len) {
        Ordering::Equal => StreamResolution::ExactHit,
        Ordering::Greater => StreamResolution::VerifiedAppend { prev_len: cached_len },
        Ordering::Less => StreamResolution::ShorterPrefix,
    }
}

/// Cached verified-stream state for a single `(source_id, dialect, transform_id)`.
pub(super) struct VerifiedEntry {
    pub(super) epoch: u64,
    pub(super) len: usize,
    pub(super) parsed: Parsed,
    /// Optional append-only backing populated only when `copy_source` is requested on a borrowed
    /// streaming source, so `selection_copy` snapshots stay `O(delta)` amortized without copying
    /// `0..len` per tick.
    pub(super) backing: Option<Rc<RefCell<EpochBacking>>>,
}

pub(super) struct VerifiedSlot {
    pub(super) entry: VerifiedEntry,
    pub(super) bytes: usize,
    used: u64,
    commit: u64,
    /// Secondary live sibling commit preserved across cross-window hits so a faster sibling
    /// advancing past `STALE_COMMITS` or `budget::STALE_WALL_AGE` cannot evict an entry another
    /// live window still displays on its last commit.
    prev_live: u64,
    /// Monotonic wall-clock instant when this slot was last inserted or hit (ZST on `wasm32`).
    touched_at: TouchedAt,
    code_tail: Option<code_tail::OpenCodeTail>,
}

impl VerifiedSlot {
    fn trim_slack(&mut self) {
        self.entry.parsed.trim_slack();
        if let Some(backing) = &self.entry.backing
            && let Ok(mut b) = backing.try_borrow_mut()
        {
            b.trim_slack();
        }
        self.bytes = bytes::verified_entry_heap_bytes(&self.entry);
    }
}

/// Count- and byte-bounded cache of hot verified streaming documents with active TTL/LRU eviction,
/// idle `rest()` eviction, and exact `procwatch` gauge accounting.
pub(super) struct VerifiedCache {
    map: HashMap<VerifiedSlotKey, VerifiedSlot, BuildHasherDefault<rune_motion::Fx>>,
    bytes: usize,
    max_bytes: usize,
    max_entries: usize,
    clock: u64,
    last_sweep: u64,
    gauge: procwatch::Lease,
}

impl VerifiedCache {
    pub(super) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            map: HashMap::default(),
            bytes: 0,
            max_bytes,
            max_entries: max_entries.max(1),
            clock: 0,
            last_sweep: 0,
            gauge: procwatch::Lease::empty(&MARKDOWN_GAUGE),
        }
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.gauge.set(self.bytes);
    }

    #[inline]
    pub(super) fn meta_of(&self, key: &VerifiedSlotKey) -> Option<(u64, usize)> {
        self.map.get(key).map(|s| (s.entry.epoch, s.entry.len))
    }

    /// Touches an exact hit in place and optionally ensures its `copy_source` backing exists.
    pub(super) fn touch_hit(
        &mut self,
        key: &VerifiedSlotKey,
        src: &str,
        need_copy_backing: bool,
    ) -> Option<(Doc, Meta, Chunks, Option<CopySourceSnap>)> {
        let now = rune::commit_generation();
        let (doc, meta, chunks, snap, grew) = {
            let slot = self.map.get_mut(key)?;
            self.clock += 1;
            slot.used = self.clock;
            if slot.commit != now && rune::is_live_commit(slot.commit) {
                slot.prev_live = slot.commit;
            }
            slot.commit = now;
            slot.touched_at = now_wall();
            let mut grew = false;
            let snap = if need_copy_backing {
                let backing = match &slot.entry.backing {
                    Some(b) if b.borrow().buf.len() >= src.len() => Rc::clone(b),
                    _ => {
                        let b = EpochBacking::from_str(src);
                        slot.entry.backing = Some(Rc::clone(&b));
                        let new_bytes = bytes::verified_entry_heap_bytes(&slot.entry);
                        self.bytes = self.bytes.saturating_sub(slot.bytes) + new_bytes;
                        slot.bytes = new_bytes;
                        grew = true;
                        b
                    }
                };
                Some(CopySourceSnap::new(&backing, src.len()))
            } else {
                None
            };
            (
                slot.entry.parsed.doc.clone(),
                slot.entry.parsed.meta.clone(),
                slot.entry.parsed.chunks.clone(),
                snap,
                grew,
            )
        };
        if grew && self.bytes > self.max_bytes {
            self.evict(now, *key);
        }
        self.sync_gauge();
        Some((doc, meta, chunks, snap))
    }

    /// Removes and returns the cached entry so its `Rc<Vec<_>>` buffers drop to strong count 1
    /// for zero-clone in-place extension outside the TLS borrow.
    pub(super) fn take(&mut self, key: &VerifiedSlotKey) -> Option<VerifiedEntry> {
        self.take_with_code_tail(key).map(|(entry, _)| entry)
    }
    fn take_with_code_tail(&mut self, key: &VerifiedSlotKey) -> Option<(VerifiedEntry, Option<code_tail::OpenCodeTail>)> {
        let slot = self.map.remove(key)?;
        self.bytes = self.bytes.saturating_sub(slot.bytes);
        self.sync_gauge();
        Some((slot.entry, slot.code_tail))
    }
    #[cfg(test)]
    pub(super) fn insert(&mut self, key: VerifiedSlotKey, entry: VerifiedEntry) { self.insert_with_code_tail(key, entry, None); }
    /// Inserts or replaces `key`, enforcing active TTL sweeps, the entry count cap, and the byte
    /// ceiling while keeping `MARKDOWN_GAUGE` exact.
    fn insert_with_code_tail(&mut self, key: VerifiedSlotKey, entry: VerifiedEntry, code_tail: Option<code_tail::OpenCodeTail>) {
        let now = rune::commit_generation();
        let wall = now_wall();
        if now > 0 && self.bytes > self.max_bytes / 2 && now.saturating_sub(self.last_sweep) >= SWEEP_INTERVAL {
            self.sweep_stale(now, wall);
        }
        let entry_bytes = bytes::verified_entry_heap_bytes(&entry);
        self.clock += 1;
        let prev_live = self
            .map
            .get(&key)
            .map(|old| {
                if old.commit != now && rune::is_live_commit(old.commit) {
                    old.commit
                } else if rune::is_live_commit(old.prev_live) {
                    old.prev_live
                } else {
                    0
                }
            })
            .unwrap_or(0);
        let slot =
            VerifiedSlot { entry, bytes: entry_bytes, used: self.clock, commit: now, prev_live, touched_at: wall, code_tail };
        if let Some(old) = self.map.insert(key, slot) {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.bytes += entry_bytes;
        if self.map.len() > self.max_entries || self.bytes > self.max_bytes {
            self.evict(now, key);
        }
        self.sync_gauge();
    }

    fn sweep_stale(&mut self, now: u64, now_wall: TouchedAt) {
        self.last_sweep = now;
        if self.map.is_empty() {
            return;
        }
        let before = self.map.len();
        let bytes = &mut self.bytes;
        self.map.retain(|_, s| {
            let keep = s.commit == 0
                || s.commit == now
                || rune::is_live_commit(s.commit)
                || rune::is_live_commit(s.prev_live)
                || (now.saturating_sub(s.commit) <= STALE_COMMITS && !wall_stale(s.touched_at, now_wall));
            if !keep {
                *bytes = bytes.saturating_sub(s.bytes);
            }
            keep
        });
        if self.map.len() < before {
            self.shrink_sparse();
        }
    }

    fn evict(&mut self, now: u64, keep: VerifiedSlotKey) {
        let byte_target = (self.max_bytes / 4) * 3;
        // Pass 1: evict cold entries (not drawn in the last two commits) oldest-first.
        let mut cold: Vec<(u64, VerifiedSlotKey)> = self
            .map
            .iter()
            .filter(|&(&k, s)| k != keep && !(now > 0 && s.commit + 1 >= now))
            .map(|(&k, s)| (s.used, k))
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut cold, |a, b| a.0 < b.0);
        for (_, k) in cold {
            if self.map.len() <= self.max_entries && self.bytes <= byte_target {
                break;
            }
            if let Some(old) = self.map.remove(&k) {
                self.bytes = self.bytes.saturating_sub(old.bytes);
            }
        }
        // Pass 2: if still over hard count or byte ceiling, evict oldest remaining entries other
        // than the just-inserted `keep` key so bounds always hold even within a single commit.
        if self.map.len() > self.max_entries || (self.bytes > self.max_bytes && self.map.len() > 1) {
            let mut rest: Vec<(u64, VerifiedSlotKey)> =
                self.map.iter().filter(|&(&k, _)| k != keep).map(|(&k, s)| (s.used, k)).collect();
            rune_core::sort::small_sort_unstable_by(&mut rest, |a, b| a.0 < b.0);
            for (_, k) in rest {
                if self.map.len() <= self.max_entries && self.bytes <= self.max_bytes {
                    break;
                }
                if let Some(old) = self.map.remove(&k) {
                    self.bytes = self.bytes.saturating_sub(old.bytes);
                }
            }
        }
        self.shrink_sparse();
    }

    fn shrink_sparse(&mut self) {
        if self.map.is_empty() {
            if self.map.capacity() > 8 {
                self.map.shrink_to_fit();
            }
            return;
        }
        let cap = (self.map.len().saturating_mul(2)).max(4);
        if self.map.capacity() > cap.saturating_mul(2) {
            self.map.shrink_to(cap);
        }
    }

    /// Sweeps stale entries older than `STALE_COMMITS` (or `budget::STALE_WALL_AGE` on native),
    /// trims excess buffer slack on quiet entries, and shrinks sparse hash-table capacity with
    /// hysteresis.
    pub(super) fn trim_unused(&mut self) {
        self.trim_unused_inner(rune::commit_generation(), now_wall());
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn trim_unused_at(&mut self, now_wall: rune::time::Instant) {
        self.trim_unused_inner(rune::commit_generation(), TouchedAt::from_instant(now_wall));
    }

    fn trim_unused_inner(&mut self, now: u64, now_wall: TouchedAt) {
        if now > 0 {
            self.sweep_stale(now, now_wall);
            let mut total = 0usize;
            for s in self.map.values_mut() {
                if s.commit > 0
                    && (now.saturating_sub(s.commit) >= SWEEP_INTERVAL || wall_stale(s.touched_at, now_wall))
                {
                    s.trim_slack();
                }
                total += s.bytes;
            }
            self.bytes = total;
        }
        self.shrink_sparse();
        self.sync_gauge();
    }

    /// Drops entries not used in any live runtime's last commit, trims excess spare capacity on
    /// surviving buffers, and shrinks sparse hash-table capacity.
    pub(super) fn rest(&mut self) {
        let now = rune::commit_generation();
        self.last_sweep = now;
        self.map.retain(|_, s| rune::is_live_commit(s.commit) || rune::is_live_commit(s.prev_live));
        let mut total = 0usize;
        for s in self.map.values_mut() {
            s.code_tail = None;
            s.trim_slack();
            total += s.bytes;
        }
        self.bytes = total;
        if self.map.is_empty() {
            if self.map.capacity() > 0 {
                self.map.shrink_to_fit();
            }
        } else {
            let cap = (self.map.len().saturating_mul(2)).max(4);
            if self.map.capacity() > crate::budget::hash_usable_cap(cap) {
                self.map.shrink_to(cap);
            }
        }
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.map.capacity()
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    #[cfg(test)]
    pub(super) fn peek(&self, key: &VerifiedSlotKey) -> Option<&VerifiedEntry> {
        self.map.get(key).map(|s| &s.entry)
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
        self.sync_gauge();
    }
}

pub(in crate::markdown) fn doc_cached_verified(
    src: &str,
    key: StreamSourceKey,
    dialect: Dialect,
    transform: Option<&InputTransform>,
    need_copy_backing: bool,
) -> (Doc, Meta, Chunks, Option<CopySourceSnap>) {
    cached_verified_in(
        &CACHE,
        src,
        key,
        super::super::parser::parse_doc_with_refs,
        false,
        dialect,
        transform,
        need_copy_backing,
    )
}

pub(in crate::markdown) fn stream_cached_verified(
    src: &str,
    key: StreamSourceKey,
    dialect: Dialect,
    transform: Option<&InputTransform>,
    need_copy_backing: bool,
) -> (Doc, Meta, Chunks, Option<CopySourceSnap>) {
    cached_verified_in(
        &STREAMS,
        src,
        key,
        super::super::stream::parse_streaming_with_refs,
        true,
        dialect,
        transform,
        need_copy_backing,
    )
}

enum BorrowOutcome {
    Hit((Doc, Meta, Chunks, Option<CopySourceSnap>)),
    InvalidProof,
    Extend { entry: VerifiedEntry, prev_len: usize, plan: Option<ExtendPlan>, code_tail: Option<code_tail::OpenCodeTail> },
    Fresh { docs_hit: Option<Parsed> },
}

/// Synchronizes `ChunkIndex` summaries for non-streaming verified entries (`doc_cached_verified`)
/// from `valid_blocks` onward, skipping `Rc::make_mut` when no full settled leaf exists yet.
#[inline]
fn sync_verified_chunks(parsed: &mut Parsed, valid_blocks: usize) {
    let (blocks, sources, tasks, _, maps) = &parsed.doc;
    let settled = blocks.len().min(parsed.meta.len()).saturating_sub(1);
    if settled < super::super::render::LEAF_SIZE && parsed.chunks.leaves().is_empty() {
        return;
    }
    Rc::make_mut(&mut parsed.chunks).sync(valid_blocks, blocks, &parsed.meta, sources, tasks, maps);
}

#[allow(clippy::too_many_arguments)]
fn cached_verified_in(
    tls: &'static rune_core::tls::LocalKey<RefCell<Cache>>,
    src: &str,
    key: StreamSourceKey,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool, Option<usize>),
    streaming: bool,
    dialect: Dialect,
    transform: Option<&InputTransform>,
    need_copy_backing: bool,
) -> (Doc, Meta, Chunks, Option<CopySourceSnap>) {
    let transform_id = transform.map(InputTransform::id);
    let slot_key = VerifiedSlotKey { source_id: key.source_id, dialect, transform_id };

    let outcome = tls.with_borrow_mut(|c| {
        let resolution = resolve_stream(c.verified.meta_of(&slot_key), key, src.len());
        match resolution {
            StreamResolution::InvalidProof => BorrowOutcome::InvalidProof,
            StreamResolution::ExactHit => {
                if let Some(hit) = c.verified.touch_hit(&slot_key, src, need_copy_backing) {
                    BorrowOutcome::Hit(hit)
                } else {
                    BorrowOutcome::Fresh { docs_hit: None }
                }
            }
            StreamResolution::VerifiedAppend { prev_len } => {
                if let Some((entry, code_tail)) = c.verified.take_with_code_tail(&slot_key) {
                    // Only attempt incremental extension when the prior parse was not rewritten by
                    // a non-identity `InputTransform`. Pass `false` for `has_transform` because
                    // `ExtendPlan::DeepTail` falls back straight to `parse_full` on non-identity
                    // edits and does not use `cut_fallback`.
                    let plan = if entry.parsed.edited {
                        None
                    } else {
                        let (allow_deep_tail, allow_table_tail) = (streaming, transform.is_none());
                        let tail_ref = code_tail.as_ref().filter(|_| allow_table_tail);
                        plan_extend(&entry.parsed, prev_len, src, allow_deep_tail, allow_table_tail, false, tail_ref)
                    };
                    BorrowOutcome::Extend { entry, prev_len, plan, code_tail }
                } else {
                    BorrowOutcome::Fresh { docs_hit: None }
                }
            }
            StreamResolution::Miss | StreamResolution::EpochMismatch | StreamResolution::ShorterPrefix => {
                // Drop any stale verified slot (leaving earlier `CopySourceSnap`s immutable).
                let _ = c.verified.take(&slot_key);
                // Probe the exact content-compare cache only when an entry of this length can
                // exist, avoiding hashing `src` on guaranteed misses.
                let docs_hit = if src.len() <= c.max_len {
                    let lookup = c.lookup_key(src, dialect, transform_id);
                    c.docs.get(&lookup as &dyn CacheLookup).cloned()
                } else {
                    None
                };
                BorrowOutcome::Fresh { docs_hit }
            }
        }
    });

    match outcome {
        BorrowOutcome::Hit(hit) => hit,
        BorrowOutcome::InvalidProof => {
            let (doc, meta, chunks) = cached_in(tls, src, parse, streaming, dialect, transform, true);
            (doc, meta, chunks, None)
        }
        BorrowOutcome::Extend { mut entry, prev_len, plan, code_tail } => {
            let (backing, snap) = if need_copy_backing {
                let b = match entry.backing.take() {
                    Some(b) if b.borrow().buf.len() == prev_len => {
                        b.borrow_mut().push_delta(&src[prev_len..]);
                        b
                    }
                    _ => EpochBacking::from_str(src),
                };
                let snap = CopySourceSnap::new(&b, src.len());
                (Some(b), Some(snap))
            } else {
                (None, None)
            };

            let (base_last_idx, allow_code_tail) = (entry.parsed.doc.0.len().saturating_sub(1), transform.is_none());
            let (mut parsed, valid_blocks, next_code_tail) = plan
                .and_then(|plan| {
                    entry.parsed.ensure_meta();
                    if let ExtendPlan::CodeTail { base_len, line_state, eof_scan } = plan {
                        return code_tail::extend_code_tail_owned(entry.parsed, base_len, code_tail?, line_state, eof_scan, src)
                            .map(|(p, t)| (p, base_last_idx, Some(t)));
                    }
                    let (p, valid) = match plan {
                        ExtendPlan::CodeTail { .. } => unreachable!(),
                        ExtendPlan::DeepTail { base_len, cut_start, min_cols, .. } => {
                            if transform.is_some_and(|t| !t.is_identity(&src[cut_start..])) {
                                None
                            } else {
                                #[cfg(test)]
                                REPARSED_BLOCKS.with(|n| n.set(n.get() + 1));
                                Some((
                                    extend_eof_deep_tail_owned(
                                        entry.parsed,
                                        base_len,
                                        (cut_start, min_cols),
                                        src,
                                        streaming,
                                    ),
                                    base_last_idx,
                                ))
                            }
                        }
                        ExtendPlan::TableTail { base_len, open, eof_scan } => table_tail::extend_table_tail_owned(
                            entry.parsed,
                            base_len,
                            open,
                            eof_scan,
                            src,
                            parse,
                            streaming,
                            dialect,
                        )
                        .map(|p| (p, base_last_idx)),
                        ExtendPlan::Cut { base_len, cut_idx, cut, eof_scan } => {
                            let valid = cut.blocks;
                            extend_owned(
                                entry.parsed,
                                base_len,
                                cut_idx,
                                cut,
                                eof_scan,
                                src,
                                parse,
                                streaming,
                                dialect,
                                transform,
                                transform.is_some(),
                            )
                            .map(|p| (p, valid))
                        }
                    }?;
                    let t = code_tail::detect_code_tail(src, &p, allow_code_tail);
                    Some((p, valid, t))
                })
                .unwrap_or_else(|| {
                    let p = parse_full(src, parse, streaming, dialect, transform, true);
                    let t = code_tail::detect_code_tail(src, &p, allow_code_tail);
                    (p, 0, t)
                });
            if !streaming {
                sync_verified_chunks(&mut parsed, valid_blocks);
            }

            let out = (parsed.doc.clone(), parsed.meta.clone(), parsed.chunks.clone(), snap);
            let next_entry = VerifiedEntry { epoch: key.epoch, len: src.len(), parsed, backing };
            tls.with_borrow_mut(|c| c.verified.insert_with_code_tail(slot_key, next_entry, next_code_tail));
            out
        }
        BorrowOutcome::Fresh { docs_hit } => {
            let mut parsed = match docs_hit {
                Some(mut p) => {
                    p.ensure_meta();
                    p
                }
                None => parse_full(src, parse, streaming, dialect, transform, true),
            };
            if !streaming {
                sync_verified_chunks(&mut parsed, 0);
            }
            let (backing, snap) = if need_copy_backing {
                let b = EpochBacking::from_str(src);
                let snap = CopySourceSnap::new(&b, src.len());
                (Some(b), Some(snap))
            } else {
                (None, None)
            };
            let next_code_tail = code_tail::detect_code_tail(src, &parsed, transform.is_none());
            let out = (parsed.doc.clone(), parsed.meta.clone(), parsed.chunks.clone(), snap);
            let next_entry = VerifiedEntry { epoch: key.epoch, len: src.len(), parsed, backing };
            tls.with_borrow_mut(|c| c.verified.insert_with_code_tail(slot_key, next_entry, next_code_tail));
            out
        }
    }
}

#[cfg(test)]
#[path = "verified_tests.rs"]
mod tests;
