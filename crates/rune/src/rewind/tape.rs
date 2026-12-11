//! The recording: one entry per presented frame, each the elements whose rect or opacity changed
//! since the frame before, in a segmented `16 KiB`-chunk zigzag-LEB128 delta ring that drops
//! frames older than the window (or over its byte budget) into a base state, so any kept frame
//! can be rebuilt.

#![forbid(unsafe_code)]

pub(crate) mod ring;

use std::collections::VecDeque;
use std::mem::size_of;

use zeroize::Zeroize;

use crate::runtime::HashMap;

pub(crate) use self::ring::{DeltaRing, FrameClock, Mark};

/// An element's presented state, quantized: x, y, w, h in hundredths of a point and opacity in
/// thousandths.
pub(crate) type Q = [i32; 5];

pub(crate) const FIELDS: usize = 5;
/// The delta header's low bits: which fields follow. Zero says the element went away.
pub(crate) const MASK_BITS: u32 = 5;
/// Maximum interned element ID packable into `Clip`'s `u32` `(id << MASK_BITS) | mask` words.
pub(crate) const MAX_ID: u32 = (1u32 << (32 - MASK_BITS)) - 1;
/// Elements known before the first frame-end compaction (`Tape::compact`).
const COMPACT_AT: usize = 2048;
/// Dead element slots past which active 30 s [`Tape::trim_unused`] runs compaction.
#[cfg(any(test, not(target_arch = "wasm32")))]
const TRIM_COMPACT_DEAD_SLOTS: usize = 512;
/// Minimum interned table size for the 25% dead-slot ratio trigger in [`Tape::trim_unused`].
#[cfg(any(test, not(target_arch = "wasm32")))]
const TRIM_COMPACT_MIN_NAMES: usize = 1024;

#[inline]
fn next_compact_at(live: usize) -> usize {
    live.saturating_add(live / 2).max(COMPACT_AT)
}

/// Interned element name on a [`Tape`] or [`Clip`](super::Clip).
///
/// Static `El::trace_name` labels and empty/redacted slots borrow `&'static str` with zero heap
/// allocation; dynamic keys and paths freeze into an exact-fit `Box<str>` with zero `String`
/// capacity-doubling slack.
#[derive(Clone, Debug, Eq)]
pub(crate) enum TapeName {
    Static(&'static str),
    Dyn(Box<str>),
}

const _: () = assert!(size_of::<TapeName>() <= size_of::<String>());

impl TapeName {
    pub(crate) const EMPTY: Self = Self::Static("");

    #[inline]
    pub(crate) fn from_dyn(mut s: String) -> Self {
        if s.is_empty() {
            if s.capacity() > 0 {
                s.zeroize();
            }
            Self::EMPTY
        } else if s.capacity() != s.len() {
            let boxed: Box<str> = Box::from(s.as_str());
            s.zeroize();
            Self::Dyn(boxed)
        } else {
            Self::Dyn(s.into_boxed_str())
        }
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Static(s) => s,
            Self::Dyn(b) => b,
        }
    }

    /// Exact Rust-heap bytes owned by this name (`0` for static/empty, `len` for dynamic `Box<str>`).
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Static(_) => 0,
            Self::Dyn(b) => b.len(),
        }
    }

    /// Volatile-zeroizes any dynamic heap buffer and resets this slot to [`Self::EMPTY`].
    #[inline]
    fn zeroize_and_clear(&mut self) {
        if let Self::Dyn(boxed) = std::mem::replace(self, Self::EMPTY) {
            let mut s = String::from(boxed);
            s.zeroize();
        }
    }
}

impl std::ops::Deref for TapeName {
    type Target = str;
    #[inline(always)]
    fn deref(&self) -> &str { self.as_str() }
}
impl AsRef<str> for TapeName {
    #[inline(always)]
    fn as_ref(&self) -> &str { self.as_str() }
}
impl PartialEq for TapeName {
    #[inline]
    fn eq(&self, other: &Self) -> bool { self.as_str() == other.as_str() }
}
impl PartialEq<str> for TapeName {
    #[inline]
    fn eq(&self, other: &str) -> bool { self.as_str() == other }
}
impl PartialEq<&str> for TapeName {
    #[inline]
    fn eq(&self, other: &&str) -> bool { self.as_str() == *other }
}

/// Rust-heap capacity held by live [`Rewind`](super::Rewind) tapes.
pub(crate) static REWIND_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.rewind");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecState {
    NeedsSync,
    Synced { writer_id: u64, viewport_bits: (u32, u32) },
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecEvent {
    Freeze,
    Resume,
    MarkNeedsSync,
    EndFullFrame { writer_id: u64, viewport_bits: (u32, u32) },
}

impl RecState {
    #[inline]
    pub(crate) fn step(&mut self, event: RecEvent) {
        *self = match (*self, event) {
            (_, RecEvent::Freeze) => RecState::Paused,
            (RecState::Paused, RecEvent::Resume) => RecState::NeedsSync,
            (state, RecEvent::Resume) => state,
            (RecState::Paused, RecEvent::MarkNeedsSync) => RecState::Paused,
            (_, RecEvent::MarkNeedsSync) => RecState::NeedsSync,
            (RecState::Paused, RecEvent::EndFullFrame { .. }) => RecState::Paused,
            (_, RecEvent::EndFullFrame { writer_id, viewport_bits }) => {
                RecState::Synced { writer_id, viewport_bits }
            }
        };
    }

    #[inline]
    pub(crate) fn is_paused(self) -> bool {
        matches!(self, RecState::Paused)
    }
}

#[inline]
fn viewport_bits(viewport: (f32, f32)) -> (u32, u32) {
    (viewport.0.to_bits(), viewport.1.to_bits())
}

fn retain_by_mask<T>(vec: &mut Vec<T>, keep: &[bool]) {
    let mut i = 0usize;
    vec.retain(|_| {
        let kept = keep[i];
        i += 1;
        kept
    });
}

fn shrink_vec_slack<T>(vec: &mut Vec<T>, floor: usize) {
    let len = vec.len();
    let trigger = len.saturating_add(len / 2).max(floor);
    if vec.capacity() > trigger {
        let target = len.saturating_add(len / 4).max(floor);
        vec.shrink_to(target);
    }
}

fn shrink_deque_slack<T>(deque: &mut VecDeque<T>, floor: usize) {
    let len = deque.len();
    let trigger = len.saturating_add(len / 2).max(floor);
    if deque.capacity() > trigger {
        let target = len.saturating_add(len / 4).max(floor);
        deque.shrink_to(target);
    }
}

#[inline]
fn vec_bytes<T>(vec: &Vec<T>) -> usize {
    vec.capacity().saturating_mul(size_of::<T>())
}

pub(crate) fn quantize(rect: [f32; 4], opacity: f32) -> Q {
    let q = |v: f32, k: f32| (v * k).round().clamp(i32::MIN as f32, i32::MAX as f32) as i32;
    [
        q(rect[0], 100.0),
        q(rect[1], 100.0),
        q(rect[2], 100.0),
        q(rect[3], 100.0),
        q(opacity, 1000.0),
    ]
}

pub(crate) struct Tape {
    pub window: f64,
    pub max_bytes: usize,
    /// Recording phase state machine: requires a full sample pass before `record_unchanged` may run.
    pub(crate) rec: RecState,
    /// When true, dynamic keys and paths are never stored in `names` at ingestion time.
    pub privacy_safe: bool,
    pub viewport: (f32, f32),
    ids: HashMap<u64, u32>,
    /// Parallel to `names`: originating runtime `NodeId.0` so `.runecap` unifies element IDs.
    pub node_ids: Vec<u64>,
    pub names: Vec<TapeName>,
    /// Parallel to `names`: true when the name came from a static `El::trace_name`.
    pub static_names: Vec<bool>,
    /// Logical UTF-8 byte length sum across `names` (including borrowed static labels), used by
    /// `Tape::bytes()` for retention accounting. Stored as `u64` so repeated references to large
    /// `'static` labels cannot overflow on 32-bit (`wasm32`) targets.
    name_bytes: u64,
    /// Exact Rust-heap bytes owned by `names` (`0` for `TapeName::Static`, `len` for
    /// `TapeName::Dyn`), used by `Tape::heap_bytes()` and `REWIND_GAUGE`.
    name_heap_bytes: usize,
    /// Total frames dropped from the ring by window age or byte-budget eviction.
    pub evicted_frames: u64,
    /// Dynamic names suppressed at ingestion while `privacy_safe` was enabled.
    pub omitted_dynamic_names: u64,
    /// Per id: its state as last recorded, and the frame serial it was last seen in.
    last: Vec<Q>,
    seen: Vec<u32>,
    present: Vec<u32>,
    next_present: Vec<u32>,
    serial: u32,
    open: Option<(f64, usize)>,
    pub clock: FrameClock,
    pub frames: VecDeque<Mark>,
    pub ring: DeltaRing,
    /// Each id's state just before the oldest kept frame (None: not on screen).
    pub base: Vec<Option<Q>>,
    /// Exact count of `Some(_)` slots in `base`, maintained in O(1) for `trim_unused()` and
    /// `compact()`.
    live_base_count: usize,
    /// Known elements past which the next frame's end forgets those nothing kept refers to.
    compact_at: usize,
    /// Evicted frames with `byte_len > 0` (evicting unchanged frames cannot free element IDs).
    #[cfg(any(test, not(target_arch = "wasm32")))]
    evicted_nonempty_frames: u64,
    /// `(names.len(), evicted_nonempty_frames)` from the last no-op active `trim_unused()` scan.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    last_trim_scan: (usize, u64),
    lease: procwatch::Lease,
}

impl Tape {
    pub(crate) fn new(window: f64, max_bytes: usize) -> Tape {
        Tape {
            window, max_bytes, rec: RecState::NeedsSync, privacy_safe: false, viewport: (0.0, 0.0),
            ids: HashMap::default(), node_ids: Vec::new(), names: Vec::new(), static_names: Vec::new(),
            name_bytes: 0, name_heap_bytes: 0, evicted_frames: 0, omitted_dynamic_names: 0,
            last: Vec::new(), seen: Vec::new(), present: Vec::new(), next_present: Vec::new(),
            serial: 0, open: None, clock: FrameClock::default(), frames: VecDeque::new(),
            ring: DeltaRing::new(), base: Vec::new(), live_base_count: 0, compact_at: COMPACT_AT,
            #[cfg(any(test, not(target_arch = "wasm32")))]
            evicted_nonempty_frames: 0,
            #[cfg(any(test, not(target_arch = "wasm32")))]
            last_trim_scan: (0, 0),
            lease: procwatch::Lease::empty(&REWIND_GAUGE),
        }
    }

    #[inline]
    pub(crate) fn is_paused(&self) -> bool {
        self.rec.is_paused()
    }

    #[inline]
    pub(crate) fn step_rec(&mut self, event: RecEvent) {
        self.rec.step(event);
    }

    /// Starts a frame presented at `t` seconds.
    pub(crate) fn begin(&mut self, t: f64, viewport: (f32, f32)) {
        if self.serial == u32::MAX {
            self.seen.fill(0);
            for &id in &self.present {
                self.seen[id as usize] = 1;
            }
            self.serial = 2;
        } else {
            self.serial += 1;
        }
        self.viewport = viewport;
        self.open = Some((t, self.ring.len()));
        self.next_present.clear();
    }

    /// One element as this frame presents it, distinguishing compile-time `static_name` tags
    /// from dynamic runtime keys/paths. When `privacy_safe` is enabled (or `secure` is true),
    /// `dynamic_name` is never invoked or stored. If an already-interned node transitions to
    /// `secure`, its stored name is cleared and zeroized in place.
    #[inline]
    pub(crate) fn sample_tagged(
        &mut self,
        node: u64,
        q: Q,
        secure: bool,
        static_name: Option<&'static str>,
        dynamic_name: impl FnOnce() -> String,
    ) {
        let id = match self.ids.get(&node) {
            Some(&id) => {
                if secure {
                    self.scrub_name(id);
                }
                id
            }
            None => {
                // Always keep secure nodes anonymous (neither dynamic keys nor static trace names).
                if secure {
                    self.omitted_dynamic_names = self.omitted_dynamic_names.saturating_add(1);
                    self.intern(node, TapeName::EMPTY, false)
                } else if let Some(s) = static_name {
                    self.intern(node, TapeName::Static(s), true)
                } else if self.privacy_safe {
                    self.omitted_dynamic_names = self.omitted_dynamic_names.saturating_add(1);
                    self.intern(node, TapeName::EMPTY, false)
                } else {
                    self.intern(node, TapeName::from_dyn(dynamic_name()), false)
                }
            }
        };
        self.record_sample(id, q);
    }

    /// Clears and zeroizes an already-interned element's name when it transitions to secure,
    /// even on frames where the node is not drawn or no longer carries a key or trace name.
    #[inline]
    pub(crate) fn scrub_node_name(&mut self, node: u64) {
        if let Some(&id) = self.ids.get(&node) {
            self.scrub_name(id);
            self.sync_gauge();
        }
    }

    fn scrub_name(&mut self, id: u32) {
        let i = id as usize;
        self.static_names[i] = false;
        let slot = &mut self.names[i];
        let old_len = slot.len();
        let old_heap = slot.heap_bytes();
        if old_heap > 0 {
            self.name_heap_bytes = self.name_heap_bytes.saturating_sub(old_heap);
        }
        if old_len > 0 {
            self.name_bytes = self.name_bytes.saturating_sub(old_len as u64);
            slot.zeroize_and_clear();
            self.omitted_dynamic_names = self.omitted_dynamic_names.saturating_add(1);
        } else {
            *slot = TapeName::EMPTY;
        }
    }

    fn intern(&mut self, node: u64, name: TapeName, is_static: bool) -> u32 {
        assert!(
            self.names.len() <= MAX_ID as usize,
            "rewind tape exceeded 27-bit element ID limit ({MAX_ID})"
        );
        let id = self.names.len() as u32;
        self.name_bytes = self.name_bytes.saturating_add(name.len() as u64);
        self.name_heap_bytes = self.name_heap_bytes.saturating_add(name.heap_bytes());
        self.node_ids.push(node);
        self.names.push(name);
        self.static_names.push(is_static);
        self.ids.insert(node, id);
        self.last.push([i32::MIN; FIELDS]);
        self.seen.push(0);
        self.base.push(None);
        id
    }

    fn record_sample(&mut self, id: u32, q: Q) {
        let i = id as usize;
        if self.seen[i] == self.serial {
            return;
        }
        // On screen last frame: sampled in the frame before this one.
        let was = self.seen[i] != 0 && self.seen[i] == self.serial.wrapping_sub(1);
        self.seen[i] = self.serial;
        self.next_present.push(id);
        // Decoders start from `[0; FIELDS]` on appearance (brand-new or after `mask == 0`).
        let prev = if was { self.last[i] } else { [0; FIELDS] };
        if self.ring.push_q_delta(id, prev, q, !was) {
            self.last[i] = q;
        }
    }

    /// Ends the frame: elements on screen last frame and not this one went away.
    pub(crate) fn end_for(&mut self, writer_id: u64) {
        let Some((t, start)) = self.open.take() else {
            return;
        };
        for &id in &self.present {
            if self.seen[id as usize] != self.serial {
                self.ring.push_entry(id, 0, &[0; FIELDS]);
            }
        }
        let Ok(byte_len) = u32::try_from(self.ring.len() - start) else {
            // Unreachable in practice: 27-bit `MAX_ID` with one entry per ID caps valid frames
            // below `u32::MAX` (~3.75 GiB for 2^27 * 30 B); roll back rather than desyncing `ring`.
            self.ring.truncate_tail(start);
            self.next_present.clear();
            self.rec.step(RecEvent::MarkNeedsSync);
            self.sync_gauge();
            return;
        };
        std::mem::swap(&mut self.present, &mut self.next_present);
        self.next_present.clear();
        self.push_frame(t, byte_len);
        self.maybe_compact_after_frame();
        self.rec.step(RecEvent::EndFullFrame {
            writer_id,
            viewport_bits: viewport_bits(self.viewport),
        });
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(crate) fn end(&mut self) {
        self.end_for(0);
    }

    /// Whether an unchanged frame from `writer_id` at `viewport` can be appended in O(1) without
    /// a full element walk.
    #[inline]
    pub(crate) fn can_record_unchanged(&self, writer_id: u64, viewport: (f32, f32)) -> bool {
        match self.rec {
            RecState::Paused => true,
            RecState::Synced { writer_id: w, viewport_bits: v } => {
                w == writer_id && v == viewport_bits(viewport) && !self.frames.is_empty()
            }
            RecState::NeedsSync => false,
        }
    }

    /// Records a frame whose keyed/trace-named elements are bit-identical to the previous frame
    /// in O(1) time without modifying `serial`, `seen`, `present`, or `last`.
    pub(crate) fn record_unchanged(&mut self, writer_id: u64, t: f64, viewport: (f32, f32)) -> bool {
        if self.rec.is_paused() {
            return true;
        }
        if !self.can_record_unchanged(writer_id, viewport) {
            return false;
        }
        self.viewport = viewport;
        self.push_frame(t, 0);
        self.maybe_compact_after_frame();
        self.sync_gauge();
        true
    }

    /// Records an incremental O(slots) frame when only a known subset of already-present tagged
    /// nodes changed their quantized rect or opacity since the previous frame.
    pub(crate) fn record_slot_deltas(
        &mut self,
        writer_id: u64,
        t: f64,
        viewport: (f32, f32),
        deltas: &[(u64, Q, bool)],
    ) -> bool {
        if self.rec.is_paused() {
            return true;
        }
        if !self.can_record_unchanged(writer_id, viewport) {
            return false;
        }
        debug_assert!(
            (0..deltas.len()).all(|a| (a + 1..deltas.len()).all(|b| deltas[a].0 != deltas[b].0)),
            "record_slot_deltas expects deduplicated node IDs"
        );
        for &(node, _, _) in deltas {
            let Some(&id) = self.ids.get(&node) else {
                return false;
            };
            if self.seen[id as usize] != self.serial {
                return false;
            }
        }
        self.viewport = viewport;
        let start = self.ring.len();
        for &(node, q, secure) in deltas {
            let id = self.ids[&node];
            if secure {
                self.scrub_name(id);
            }
            let i = id as usize;
            if self.ring.push_q_delta(id, self.last[i], q, false) {
                self.last[i] = q;
            }
        }
        let Ok(byte_len) = u32::try_from(self.ring.len() - start) else {
            self.ring.truncate_tail(start);
            self.rec.step(RecEvent::MarkNeedsSync);
            self.sync_gauge();
            return false;
        };
        self.push_frame(t, byte_len);
        self.maybe_compact_after_frame();
        self.sync_gauge();
        true
    }

    fn maybe_compact_after_frame(&mut self) {
        if self.names.len() >= self.compact_at {
            self.compact_with_min_dead(1);
            self.compact_at = next_compact_at(self.names.len());
            self.shrink_slack();
        }
    }

    fn shrink_slack(&mut self) {
        let ids_len = self.ids.len();
        let ids_trigger = ids_len.saturating_add(ids_len / 2).max(32);
        if self.ids.capacity() > ids_trigger {
            let ids_target = ids_len.saturating_add(ids_len / 4).max(32);
            self.ids.shrink_to(ids_target);
        }
        self.ring.shrink_chunk_table();
        self.clock.shrink_slack();
        shrink_deque_slack(&mut self.frames, 64);
        shrink_vec_slack(&mut self.present, 32);
        shrink_vec_slack(&mut self.next_present, 32);
        shrink_vec_slack(&mut self.node_ids, 32);
        shrink_vec_slack(&mut self.names, 32);
        shrink_vec_slack(&mut self.static_names, 32);
        shrink_vec_slack(&mut self.last, 32);
        shrink_vec_slack(&mut self.seen, 32);
        shrink_vec_slack(&mut self.base, 32);
    }

    /// O(1) upper bound on dead element slots (`names.len() - max(live_base_count, present.len())`).
    ///
    /// May over-count when `base` and `present` hold disjoint live elements or when recently
    /// disappeared elements are still referenced in `ring`; [`Self::trim_unused`] verifies the
    /// exact dead count before rewriting the ring.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn dead_slots_upper_bound(&self) -> usize {
        let live_floor = self.live_base_count.max(self.present.len());
        self.names.len().saturating_sub(live_floor)
    }

    /// Active soft trim (30 s cadence): compacts forgotten dead element IDs once actual dead slots
    /// reach the threshold (`>= 512`, or `names.len() >= 1024 && dead_slots * 4 >= names.len()`),
    /// tightens slack capacities on all tables, and syncs `REWIND_GAUGE`.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn trim_unused(&mut self) {
        if self.rec.is_paused() || self.open.is_some() {
            return;
        }
        let total = self.names.len();
        let ratio_min = if total >= TRIM_COMPACT_MIN_NAMES {
            total.div_ceil(4)
        } else {
            usize::MAX
        };
        let min_dead = TRIM_COMPACT_DEAD_SLOTS.min(ratio_min);
        if self.dead_slots_upper_bound() >= min_dead
            && (total, self.evicted_nonempty_frames) != self.last_trim_scan
        {
            if self.compact_with_min_dead(min_dead) {
                self.compact_at = next_compact_at(self.names.len());
                self.last_trim_scan = (0, 0);
            } else {
                self.last_trim_scan = (total, self.evicted_nonempty_frames);
            }
        }
        self.shrink_slack();
        self.sync_gauge();
    }

    /// A window at rest: forgets the elements nothing kept refers to now and gives back the space
    /// the ring and element tables grew to.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn rest(&mut self) {
        if self.rec.is_paused() || self.open.is_some() {
            return;
        }
        self.compact_with_min_dead(1);
        self.compact_at = next_compact_at(self.names.len());
        self.last_trim_scan = (0, 0);
        self.ids.shrink_to_fit();
        self.ring.shrink_to_fit();
        self.clock.shrink_to_fit();
        self.frames.shrink_to_fit();
        self.present.shrink_to_fit();
        self.next_present.shrink_to_fit();
        self.node_ids.shrink_to_fit();
        self.names.shrink_to_fit();
        self.static_names.shrink_to_fit();
        self.last.shrink_to_fit();
        self.seen.shrink_to_fit();
        self.base.shrink_to_fit();
        self.sync_gauge();
    }

    /// Forgets elements nothing kept refers to (not on screen, not in `base`, and in no kept frame)
    /// when at least `min_dead` slots can be reclaimed. Returns `true` if compaction ran.
    fn compact_with_min_dead(&mut self, min_dead: usize) -> bool {
        if self.open.is_some() {
            return false;
        }
        if self.names.is_empty()
            || self.live_base_count == self.names.len()
            || self.present.len() == self.names.len()
        {
            self.next_present.clear();
            return false;
        }
        let mut keep = vec![false; self.names.len()];
        for &id in &self.present {
            keep[id as usize] = true;
        }
        for (k, b) in keep.iter_mut().zip(&self.base) {
            *k |= b.is_some();
        }
        // Check `present ∪ base` before scanning `ring`: disjoint live sets exit in O(names).
        let unkept_before_ring = keep.iter().filter(|&&k| !k).count();
        if unkept_before_ring < min_dead {
            self.next_present.clear();
            return false;
        }
        self.ring.mark_live_ids(&self.frames, &mut keep);
        let actual_dead = keep.iter().filter(|&&k| !k).count();
        if actual_dead < min_dead {
            self.next_present.clear();
            return false;
        }
        let mut map = vec![u32::MAX; keep.len()];
        let mut next = 0u32;
        for (m, k) in map.iter_mut().zip(&keep) {
            if *k {
                *m = next;
                next += 1;
            }
        }
        retain_by_mask(&mut self.node_ids, &keep);
        retain_by_mask(&mut self.names, &keep);
        retain_by_mask(&mut self.static_names, &keep);
        self.name_bytes = self
            .names
            .iter()
            .fold(0u64, |acc, n| acc.saturating_add(n.len() as u64));
        self.name_heap_bytes = self.names.iter().map(TapeName::heap_bytes).sum();
        retain_by_mask(&mut self.last, &keep);
        retain_by_mask(&mut self.seen, &keep);
        retain_by_mask(&mut self.base, &keep);
        debug_assert_eq!(
            self.live_base_count,
            self.base.iter().filter(|b| b.is_some()).count()
        );
        self.ids.retain(|_, id| {
            *id = map[*id as usize];
            *id != u32::MAX
        });
        for id in &mut self.present {
            *id = map[*id as usize];
        }
        self.next_present.clear();
        self.ring.remap_ids(&mut self.frames, &map);
        true
    }

    fn push_frame(&mut self, t: f64, byte_len: u32) {
        let t = self.clock.sanitize(t, self.frames.is_empty());
        // Fold prior clock-domain frames into `base` on a genuine backwards jump (> 10 us) so
        // kept timestamps stay strictly monotonic without falsely tripping on sub-us rounding.
        if !self.frames.is_empty() && t + 1e-5 < self.clock.last_time() {
            while !self.frames.is_empty() {
                self.evict_front_frame();
            }
        }
        let dt_us = self.clock.push(t, self.frames.is_empty());
        self.frames.push_back(Mark { dt_us, byte_len });
        self.evict(t);
    }

    fn evict_front_frame(&mut self) {
        let Some(mark) = self.frames.pop_front() else { return };
        self.evicted_frames = self.evicted_frames.saturating_add(1);
        #[cfg(any(test, not(target_arch = "wasm32")))]
        if mark.byte_len > 0 {
            self.evicted_nonempty_frames = self.evicted_nonempty_frames.saturating_add(1);
        }
        self.ring.drain_frame_into_base(mark.byte_len as usize, &mut self.base, &mut self.live_base_count);
        self.clock.on_pop_front(self.frames.front_mut());
    }

    fn evict(&mut self, now: f64) {
        while self.frames.len() > 1 {
            let front_t = self.clock.base_t;
            let expired = now.is_finite()
                && (!front_t.is_finite() || front_t > now + 1e-5 || now - front_t > self.window);
            if !expired && self.bytes() <= self.max_bytes { break; }
            self.evict_front_frame();
        }
    }

    /// What the recording holds, roughly: deltas, frame marks, names and per-element state.
    pub(crate) fn bytes(&self) -> usize {
        let name_bytes = usize::try_from(self.name_bytes).unwrap_or(usize::MAX);
        let per_slot = size_of::<TapeName>() + 2 * size_of::<Q>() + 16;
        self.ring
            .len()
            .saturating_add(self.frames.len().saturating_mul(size_of::<Mark>()))
            .saturating_add(self.clock.bytes())
            .saturating_add(name_bytes)
            .saturating_add(self.node_ids.len().saturating_mul(size_of::<u64>()))
            .saturating_add(self.static_names.len())
            .saturating_add(self.names.len().saturating_mul(per_slot))
    }

    /// Estimated retained Rust-heap capacity of this tape in bytes (O(1), for `procwatch::Gauge::heap`).
    pub(crate) fn heap_bytes(&self) -> usize {
        let id_buckets = match self.ids.capacity() {
            0 => 0,
            c if c < 8 => (c + 1).next_power_of_two(),
            c => (c.saturating_mul(8) / 7).next_power_of_two(),
        };
        let ids_bytes = if id_buckets == 0 {
            0
        } else {
            id_buckets.saturating_mul(size_of::<(u64, u32)>() + 1).saturating_add(16)
        };
        self.ring
            .heap_bytes()
            .saturating_add(self.frames.capacity().saturating_mul(size_of::<Mark>()))
            .saturating_add(self.clock.heap_bytes())
            .saturating_add(self.name_heap_bytes)
            .saturating_add(vec_bytes(&self.names))
            .saturating_add(vec_bytes(&self.node_ids))
            .saturating_add(vec_bytes(&self.static_names))
            .saturating_add(vec_bytes(&self.last))
            .saturating_add(vec_bytes(&self.seen))
            .saturating_add(vec_bytes(&self.base))
            .saturating_add(vec_bytes(&self.present))
            .saturating_add(vec_bytes(&self.next_present))
            .saturating_add(ids_bytes)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.heap_bytes());
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn gauge_bytes(&self) -> usize { self.lease.bytes() }
    #[cfg(test)]
    #[inline]
    pub(crate) fn name_heap_bytes(&self) -> usize { self.name_heap_bytes }
    #[cfg(test)]
    #[inline]
    pub(crate) fn live_base_count(&self) -> usize { self.live_base_count }
    #[cfg(test)]
    #[inline]
    pub(crate) fn compact_at(&self) -> usize { self.compact_at }

    /// Decodes a frozen [`Clip`](super::Clip) frame's expanded absolute words into
    /// `(id, mask, values)` entries.
    pub(crate) fn decode(words: &[u32], each: impl FnMut(u32, u32, &Q)) {
        ring::decode_words(words, each);
    }
}
