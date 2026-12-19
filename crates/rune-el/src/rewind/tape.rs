//! The recording: one entry per presented frame, each the elements whose rect or opacity changed
//! since the frame before, in a segmented `16 KiB`-chunk zigzag-LEB128 delta ring that drops
//! frames older than the window (or over its byte budget) into a base state, so any kept frame
//! can be rebuilt.

#![forbid(unsafe_code)]

mod budget;
mod name;
#[doc(hidden)] pub mod ring;

use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TAPE_ID: AtomicU64 = AtomicU64::new(1);

use crate::runtime::HashMap;

#[doc(hidden)] pub use self::name::{RecEvent, RecState, StableKey, TapeName};
use self::name::{vec_bytes, viewport_bits};
#[doc(hidden)] pub use self::ring::{DeltaRing, FrameClock, Mark};

/// An element's presented state, quantized: x, y, w, h in hundredths of a point and opacity in
/// thousandths.
#[doc(hidden)] pub type Q = [i32; 5];

#[doc(hidden)] pub const FIELDS: usize = 5;
/// The delta header's low bits: which fields follow. Zero says the element went away.
#[doc(hidden)] pub const MASK_BITS: u32 = 5;
/// Maximum interned element ID packable into `Clip`'s `u32` `(id << MASK_BITS) | mask` words.
#[doc(hidden)] pub const MAX_ID: u32 = (1u32 << (32 - MASK_BITS)) - 1;
/// Elements known before the first frame-end compaction (`Tape::compact`).
const COMPACT_AT: usize = 2048;

/// Rust-heap capacity held by live [`Rewind`](super::Rewind) tapes.
#[doc(hidden)] pub static REWIND_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.rewind");

#[doc(hidden)] pub fn quantize(rect: [f32; 4], opacity: f32) -> Q {
    let q = |v: f32, k: f32| (v * k).round().clamp(i32::MIN as f32, i32::MAX as f32) as i32;
    [
        q(rect[0], 100.0),
        q(rect[1], 100.0),
        q(rect[2], 100.0),
        q(rect[3], 100.0),
        q(opacity, 1000.0),
    ]
}

#[doc(hidden)] pub struct Tape {
    pub window: f64,
    pub max_bytes: usize,
    /// Recording phase state machine: requires a full sample pass before `record_unchanged` may run.
    #[doc(hidden)] pub rec: RecState,
    /// When true, dynamic keys and paths are never stored in `names` at ingestion time.
    pub privacy_safe: bool,
    pub viewport: (f32, f32),
    ids: HashMap<StableKey, u32>,
    /// Parallel to `names`: immutable 128-bit stable identity per interned slot so `.runecap`
    /// snapshots, historical semantic deltas, and timeline elements share one stable capture ID.
    pub element_keys: Vec<StableKey>,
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
    /// Parallel to `names`: exact count of encoded delta entries in `ring` referencing each slot
    /// (stickily saturating at `u32::MAX`), maintained in O(1) on push and eviction.
    ring_refs: Vec<u32>,
    /// Reclaimed dead slot IDs (`ring_refs == 0`, `base.is_none()`, not in `present`), already
    /// removed from `ids` with `names` cleared to `TapeName::EMPTY` and `element_keys` set to
    /// `StableKey::free_slot(id)`.
    free_slots: Vec<u32>,
    /// Reusable compaction mark scratch (`len == 0` between compactions).
    keep_scratch: Vec<bool>,
    /// Reusable compaction ID-remap scratch (`len == 0` between compactions).
    map_scratch: Vec<u32>,
    #[cfg(any(test, feature = "test-helpers"))]
    ring_remaps: u64,
    /// Unique monotonic ID per `Tape` instance so swapping attached `Rewind` tapes invalidates caches.
    tape_id: u64,
    /// Monotonic epoch bumped whenever dead-ID compaction remaps interned slot indices.
    compaction_epoch: u64,
    /// Last observed `names.len()` so compaction run in `budget.rs` is detected in O(1).
    tracked_names_len: usize,
    /// Bumped whenever `record_resolved_slot_deltas` mutates `last` without advancing `serial`.
    delta_epoch: u64,
    lease: procwatch::Lease,
}

impl Tape {
    #[doc(hidden)] pub fn new(window: f64, max_bytes: usize) -> Tape {
        Tape {
            window,
            max_bytes,
            rec: RecState::NeedsSync,
            privacy_safe: false,
            viewport: (0.0, 0.0),
            ids: HashMap::default(),
            element_keys: Vec::new(),
            names: Vec::new(),
            static_names: Vec::new(),
            name_bytes: 0,
            name_heap_bytes: 0,
            evicted_frames: 0,
            omitted_dynamic_names: 0,
            last: Vec::new(),
            seen: Vec::new(),
            present: Vec::new(),
            next_present: Vec::new(),
            serial: 0,
            open: None,
            clock: FrameClock::default(),
            frames: VecDeque::new(),
            ring: DeltaRing::new(),
            base: Vec::new(),
            live_base_count: 0,
            compact_at: COMPACT_AT,
            ring_refs: Vec::new(),
            free_slots: Vec::new(),
            keep_scratch: Vec::new(),
            map_scratch: Vec::new(),
            #[cfg(any(test, feature = "test-helpers"))]
            ring_remaps: 0,
            tape_id: NEXT_TAPE_ID.fetch_add(1, Ordering::Relaxed),
            compaction_epoch: 0,
            tracked_names_len: 0,
            delta_epoch: 0,
            lease: procwatch::Lease::empty(&REWIND_GAUGE),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn tape_id(&self) -> u64 {
        self.tape_id
    }

    #[inline]
    #[doc(hidden)] pub fn serial(&self) -> u32 {
        self.serial
    }

    #[inline]
    #[doc(hidden)] pub fn delta_epoch(&self) -> u64 {
        self.delta_epoch
    }

    /// Detects any dead-ID compaction that shrunk `names` since the last observation and bumps
    /// `compaction_epoch`, invalidating cached slot indices.
    #[inline]
    #[doc(hidden)] pub fn sync_compaction_epoch(&mut self) -> u64 {
        let len = self.names.len();
        if len < self.tracked_names_len {
            self.compaction_epoch = self.compaction_epoch.wrapping_add(1);
            self.tracked_names_len = len;
        } else if len > self.tracked_names_len {
            self.tracked_names_len = len;
        }
        self.compaction_epoch
    }

    #[inline]
    #[doc(hidden)] pub fn is_paused(&self) -> bool {
        self.rec.is_paused()
    }

    #[inline]
    #[doc(hidden)] pub fn step_rec(&mut self, event: RecEvent) {
        self.rec.step(event);
    }

    /// Starts a frame presented at `t` seconds.
    #[doc(hidden)] pub fn begin(&mut self, t: f64, viewport: (f32, f32)) {
        self.sync_compaction_epoch();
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
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn sample_tagged(
        &mut self,
        node: u64,
        q: Q,
        secure: bool,
        static_name: Option<&'static str>,
        dynamic_name: impl FnOnce() -> String,
    ) {
        let _ = self.sample_tagged_with(
            StableKey::from_raw_node(node),
            q,
            secure,
            static_name,
            || TapeName::from_dyn(dynamic_name()),
        );
    }

    /// Borrowed `&str` counterpart to [`Self::sample_tagged`], keyed by collision-resistant
    /// 128-bit [`StableKey`] (immutable per slot across remounts) and interning dynamic keys/paths
    /// into an exact-fit `Box<str>` in one allocation without an intermediate `String`.
    #[inline]
    #[doc(hidden)] pub fn sample_tagged_str<'a>(
        &mut self,
        key: StableKey,
        q: Q,
        secure: bool,
        static_name: Option<&'static str>,
        dynamic_name: impl FnOnce() -> &'a str,
    ) {
        let _ = self.sample_tagged_with(key, q, secure, static_name, || {
            TapeName::from_str(dynamic_name())
        });
    }

    /// Samples `key` in O(1) via `cached_slot` when `element_keys[cached_slot] == key`,
    /// falling back to `ids` lookup/interning otherwise, and returns the resolved slot ID.
    #[inline]
    #[doc(hidden)] pub fn sample_cached_slot<'a>(
        &mut self,
        cached_slot: u32,
        key: StableKey,
        q: Q,
        secure: bool,
        static_name: Option<&'static str>,
        dynamic_name: impl FnOnce() -> &'a str,
    ) -> u32 {
        let idx = cached_slot as usize;
        if idx < self.element_keys.len() && self.element_keys[idx] == key {
            if secure {
                self.scrub_name(cached_slot);
            }
            self.record_sample(cached_slot, q);
            return cached_slot;
        }
        self.sample_tagged_with(key, q, secure, static_name, || {
            TapeName::from_str(dynamic_name())
        })
    }

    #[inline]
    fn sample_tagged_with(
        &mut self,
        key: StableKey,
        q: Q,
        secure: bool,
        static_name: Option<&'static str>,
        make_dyn: impl FnOnce() -> TapeName,
    ) -> u32 {
        let (id, existed) = match self.ids.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => (*entry.get(), true),
            std::collections::hash_map::Entry::Vacant(entry) => {
                // Always keep secure nodes anonymous (neither dynamic keys nor static trace names).
                let (name, is_static) = if secure {
                    self.omitted_dynamic_names = self.omitted_dynamic_names.saturating_add(1);
                    (TapeName::EMPTY, false)
                } else if let Some(s) = static_name {
                    (TapeName::Static(s), true)
                } else if self.privacy_safe {
                    self.omitted_dynamic_names = self.omitted_dynamic_names.saturating_add(1);
                    (TapeName::EMPTY, false)
                } else {
                    (make_dyn(), false)
                };
                self.name_bytes = self.name_bytes.saturating_add(name.len() as u64);
                self.name_heap_bytes = self.name_heap_bytes.saturating_add(name.heap_bytes());
                if let Some(id) = self.free_slots.pop() {
                    let i = id as usize;
                    debug_assert_eq!(self.ring_refs[i], 0);
                    debug_assert!(self.base[i].is_none());
                    self.element_keys[i] = key;
                    self.names[i] = name;
                    self.static_names[i] = is_static;
                    entry.insert(id);
                    self.last[i] = [i32::MIN; FIELDS];
                    self.seen[i] = 0;
                    self.base[i] = None;
                    self.ring_refs[i] = 0;
                    (id, false)
                } else {
                    assert!(
                        self.names.len() <= MAX_ID as usize,
                        "rewind tape exceeded 27-bit element ID limit ({MAX_ID})"
                    );
                    let id = self.names.len() as u32;
                    self.element_keys.push(key);
                    self.names.push(name);
                    self.tracked_names_len = self.names.len();
                    self.static_names.push(is_static);
                    entry.insert(id);
                    self.last.push([i32::MIN; FIELDS]);
                    self.seen.push(0);
                    self.base.push(None);
                    self.ring_refs.push(0);
                    (id, false)
                }
            }
        };
        if existed && secure {
            self.scrub_name(id);
        }
        self.record_sample(id, q);
        id
    }

    /// Clears and zeroizes an already-interned element's name when it transitions to secure,
    /// even on frames where the node is not drawn or no longer carries a key or trace name.
    #[inline]
    #[doc(hidden)] pub fn scrub_key_name(&mut self, key: StableKey) {
        if let Some(&id) = self.ids.get(&key) {
            self.scrub_name(id);
            self.sync_gauge();
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn scrub_node_name(&mut self, node: u64) {
        self.scrub_key_name(StableKey::from_raw_node(node));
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
            bump_ring_ref(&mut self.ring_refs, id);
        }
    }

    /// Ends the frame: elements on screen last frame and not this one went away.
    #[doc(hidden)] pub fn end_for(&mut self, writer_id: u64) {
        let Some((t, start)) = self.open.take() else {
            return;
        };
        for &id in &self.present {
            if self.seen[id as usize] != self.serial {
                self.ring.push_entry(id, 0, &[0; FIELDS]);
                bump_ring_ref(&mut self.ring_refs, id);
            }
        }
        let Ok(byte_len) = u32::try_from(self.ring.len() - start) else {
            // Unreachable in practice: 27-bit `MAX_ID` with one entry per ID caps valid frames
            // below `u32::MAX` (~3.75 GiB for 2^27 * 30 B); roll back rather than desyncing `ring`.
            self.rollback_ring_tail(start);
            self.next_present.clear();
            self.reclaim_aborted_frame_slots();
            self.rec.step(RecEvent::MarkNeedsSync);
            self.sync_gauge();
            return;
        };
        std::mem::swap(&mut self.present, &mut self.next_present);
        self.next_present.clear();
        self.push_frame(t, byte_len);
        self.maybe_compact_after_frame();
        self.sync_compaction_epoch();
        self.rec.step(RecEvent::EndFullFrame {
            writer_id,
            viewport_bits: viewport_bits(self.viewport),
        });
        self.sync_gauge();
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn end(&mut self) {
        self.end_for(0);
    }

    /// Whether an unchanged frame from `writer_id` at `viewport` can be appended in O(1) without
    /// a full element walk.
    #[inline]
    #[doc(hidden)] pub fn can_record_unchanged(&self, writer_id: u64, viewport: (f32, f32)) -> bool {
        match self.rec {
            RecState::Paused => true,
            RecState::Synced {
                writer_id: w,
                viewport_bits: v,
            } => w == writer_id && v == viewport_bits(viewport) && !self.frames.is_empty(),
            RecState::NeedsSync => false,
        }
    }

    /// Records a frame whose keyed/trace-named elements are bit-identical to the previous frame
    /// in O(1) time without modifying `serial`, `seen`, `present`, or `last`.
    #[doc(hidden)] pub fn record_unchanged(
        &mut self,
        writer_id: u64,
        t: f64,
        viewport: (f32, f32),
    ) -> bool {
        if self.rec.is_paused() {
            return true;
        }
        if !self.can_record_unchanged(writer_id, viewport) {
            return false;
        }
        self.sync_compaction_epoch();
        self.viewport = viewport;
        self.push_frame(t, 0);
        self.maybe_compact_after_frame();
        self.sync_compaction_epoch();
        self.sync_gauge();
        true
    }

    /// Looks up the interned slot ID for `key` regardless of whether it was seen last frame.
    #[inline]
    #[doc(hidden)] pub fn lookup_slot(&self, key: StableKey) -> Option<u32> {
        self.ids.get(&key).copied()
    }

    /// Looks up the interned slot ID for `key` when it was present on the previous frame.
    #[inline]
    #[doc(hidden)] pub fn lookup_present_slot(&self, key: StableKey) -> Option<u32> {
        let &id = self.ids.get(&key)?;
        (self.seen[id as usize] == self.serial).then_some(id)
    }

    /// Returns true in O(1) when `slot` currently maps to `key` and was present on the last frame.
    #[inline]
    #[doc(hidden)] pub fn is_present_slot_for_key(&self, slot: u32, key: StableKey) -> bool {
        let i = slot as usize;
        i < self.element_keys.len()
            && self.element_keys[i] == key
            && self.seen[i] == self.serial
    }

    /// Last quantized state recorded for valid interned `slot`.
    #[inline]
    #[doc(hidden)] pub fn last_q(&self, slot: u32) -> Q {
        self.last[slot as usize]
    }

    /// Records an incremental O(slots) frame for pre-resolved interned slot IDs `(slot_id as u64,
    /// q, secure)` that were all present on the previous frame.
    #[doc(hidden)] pub fn record_resolved_slot_deltas(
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
            "record_resolved_slot_deltas expects deduplicated slot IDs"
        );
        self.sync_compaction_epoch();
        for &(slot_u64, _, _) in deltas {
            let Ok(id) = u32::try_from(slot_u64) else {
                return false;
            };
            if self.seen.get(id as usize).copied() != Some(self.serial) {
                return false;
            }
        }
        self.delta_epoch = self.delta_epoch.wrapping_add(1);
        self.viewport = viewport;
        let start = self.ring.len();
        for &(slot_u64, q, secure) in deltas {
            let id = slot_u64 as u32;
            if secure {
                self.scrub_name(id);
            }
            let i = id as usize;
            if self.ring.push_q_delta(id, self.last[i], q, false) {
                self.last[i] = q;
                bump_ring_ref(&mut self.ring_refs, id);
            }
        }
        let Ok(byte_len) = u32::try_from(self.ring.len() - start) else {
            self.rollback_ring_tail(start);
            self.rec.step(RecEvent::MarkNeedsSync);
            self.sync_gauge();
            return false;
        };
        self.push_frame(t, byte_len);
        self.maybe_compact_after_frame();
        self.sync_compaction_epoch();
        self.sync_gauge();
        true
    }

    /// Records pre-validated, deduplicated, non-secure `(slot_id, q)` deltas for targets that were
    /// already present on the previous frame without bumping `delta_epoch`.
    #[doc(hidden)] pub fn record_slot_q_deltas(
        &mut self,
        writer_id: u64,
        t: f64,
        viewport: (f32, f32),
        deltas: &[(u32, Q)],
    ) -> bool {
        if self.rec.is_paused() {
            return true;
        }
        if !self.can_record_unchanged(writer_id, viewport) {
            return false;
        }
        self.viewport = viewport;
        let start = self.ring.len();
        for &(id, q) in deltas {
            let i = id as usize;
            if self.ring.push_q_delta(id, self.last[i], q, false) {
                self.last[i] = q;
                bump_ring_ref(&mut self.ring_refs, id);
            }
        }
        let Ok(byte_len) = u32::try_from(self.ring.len() - start) else {
            self.rollback_ring_tail(start);
            self.rec.step(RecEvent::MarkNeedsSync);
            self.sync_gauge();
            return false;
        };
        self.push_frame(t, byte_len);
        self.maybe_compact_after_frame();
        self.sync_compaction_epoch();
        self.sync_gauge();
        true
    }

    /// Test helper: resolves raw node IDs to present interned slots and delegates to
    /// [`Self::record_resolved_slot_deltas`].
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn record_slot_deltas(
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
        let mut resolved = Vec::with_capacity(deltas.len());
        for &(node, q, secure) in deltas {
            let Some(id) = self.lookup_present_slot(StableKey::from_raw_node(node)) else {
                return false;
            };
            resolved.push((u64::from(id), q, secure));
        }
        self.record_resolved_slot_deltas(writer_id, t, viewport, &resolved)
    }

    /// What the recording holds, roughly: deltas, frame marks, names and per-element state.
    #[doc(hidden)] pub fn bytes(&self) -> usize {
        let name_bytes = usize::try_from(self.name_bytes).unwrap_or(usize::MAX);
        let per_slot = size_of::<TapeName>() + 2 * size_of::<Q>() + 16;
        self.ring
            .len()
            .saturating_add(self.frames.len().saturating_mul(size_of::<Mark>()))
            .saturating_add(self.clock.bytes())
            .saturating_add(name_bytes)
            .saturating_add(
                self.element_keys
                    .len()
                    .saturating_mul(size_of::<StableKey>()),
            )
            .saturating_add(self.static_names.len())
            .saturating_add(self.names.len().saturating_mul(per_slot))
    }

    /// Estimated retained Rust-heap capacity of this tape in bytes (O(1), for `procwatch::Gauge::heap`).
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        let id_buckets = match self.ids.capacity() {
            0 => 0,
            c if c < 8 => (c + 1).next_power_of_two(),
            c => (c.saturating_mul(8) / 7).next_power_of_two(),
        };
        let ids_bytes = if id_buckets == 0 {
            0
        } else {
            id_buckets
                .saturating_mul(size_of::<(StableKey, u32)>() + 1)
                .saturating_add(16)
        };
        self.ring
            .heap_bytes()
            .saturating_add(self.frames.capacity().saturating_mul(size_of::<Mark>()))
            .saturating_add(self.clock.heap_bytes())
            .saturating_add(self.name_heap_bytes)
            .saturating_add(vec_bytes(&self.names))
            .saturating_add(vec_bytes(&self.element_keys))
            .saturating_add(vec_bytes(&self.static_names))
            .saturating_add(vec_bytes(&self.last))
            .saturating_add(vec_bytes(&self.seen))
            .saturating_add(vec_bytes(&self.base))
            .saturating_add(vec_bytes(&self.ring_refs))
            .saturating_add(vec_bytes(&self.free_slots))
            .saturating_add(vec_bytes(&self.keep_scratch))
            .saturating_add(vec_bytes(&self.map_scratch))
            .saturating_add(vec_bytes(&self.present))
            .saturating_add(vec_bytes(&self.next_present))
            .saturating_add(ids_bytes)
    }

    #[cold]
    #[inline(never)]
    fn rollback_ring_tail(&mut self, start: usize) {
        self.ring.truncate_tail(start);
        self.ring_refs.fill(0);
        self.ring.count_live_refs(&self.frames, &mut self.ring_refs);
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.heap_bytes());
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn gauge_bytes(&self) -> usize {
        self.lease.bytes()
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn name_heap_bytes(&self) -> usize {
        self.name_heap_bytes
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn live_base_count(&self) -> usize {
        self.live_base_count
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn compact_at(&self) -> usize {
        self.compact_at
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn next_present_capacity(&self) -> usize {
        self.next_present.capacity()
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn compaction_epoch(&self) -> u64 {
        self.compaction_epoch
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn ring_live_scans(&self) -> u64 {
        0
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn ring_remaps(&self) -> u64 {
        self.ring_remaps
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn ring_ref(&self, id: u32) -> u32 {
        self.ring_refs[id as usize]
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn free_slots_len(&self) -> usize {
        self.free_slots.len()
    }

    /// Decodes a frozen [`Clip`](super::Clip) frame's expanded absolute words into
    /// `(id, mask, values)` entries.
    #[doc(hidden)] pub fn decode(words: &[u32], each: impl FnMut(u32, u32, &Q)) {
        ring::decode_words(words, each);
    }
}

#[inline]
fn bump_ring_ref(ring_refs: &mut [u32], id: u32) {
    let r = &mut ring_refs[id as usize];
    *r = r.saturating_add(1);
}
