//! The recording: one entry per presented frame, each the elements whose rect or opacity changed
//! since the frame before, in a ring that drops frames older than the window (or over its byte
//! budget) into a base state, so any kept frame can be rebuilt.

use std::collections::VecDeque;

use zeroize::Zeroize;

use crate::runtime::HashMap;

/// An element's presented state, quantized: x, y, w, h in hundredths of a point and opacity in
/// thousandths.
pub(crate) type Q = [i32; 5];

pub(crate) const FIELDS: usize = 5;
/// The delta header's low bits: which fields follow. Zero says the element went away.
const MASK_BITS: u32 = 5;
/// Elements known before the first compaction (`Tape::compact`).
const COMPACT_AT: usize = 4096;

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

const _: () = assert!(std::mem::size_of::<TapeName>() <= std::mem::size_of::<String>());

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
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for TapeName {
    #[inline(always)]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for TapeName {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<str> for TapeName {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for TapeName {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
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

fn shrink_vec_2x<T>(vec: &mut Vec<T>, floor: usize) {
    let cap = vec.len().saturating_mul(2).max(floor);
    if vec.capacity() > cap {
        vec.shrink_to(cap);
    }
}

fn shrink_deque_2x<T>(deque: &mut VecDeque<T>, floor: usize) {
    let cap = deque.len().saturating_mul(2).max(floor);
    if deque.capacity() > cap {
        deque.shrink_to(cap);
    }
}

pub(crate) fn quantize(rect: [f32; 4], opacity: f32) -> Q {
    let q = |v: f32, k: f32| (v * k).round().clamp(i32::MIN as f32, i32::MAX as f32) as i32;
    [q(rect[0], 100.0), q(rect[1], 100.0), q(rect[2], 100.0), q(rect[3], 100.0), q(opacity, 1000.0)]
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Mark {
    /// Seconds on the window's clock.
    pub t: f64,
    /// Words this frame's deltas take in `words`.
    pub len: u32,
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
    pub frames: VecDeque<Mark>,
    pub words: VecDeque<u32>,
    /// Each id's state just before the oldest kept frame (None: not on screen).
    pub base: Vec<Option<Q>>,
    /// Known elements past which the next frame's end forgets those nothing kept refers to.
    compact_at: usize,
    lease: procwatch::Lease,
}

impl Tape {
    pub(crate) fn new(window: f64, max_bytes: usize) -> Tape {
        Tape {
            window, max_bytes, rec: RecState::NeedsSync, privacy_safe: false, viewport: (0.0, 0.0),
            ids: HashMap::default(), node_ids: Vec::new(), names: Vec::new(), static_names: Vec::new(),
            name_bytes: 0, name_heap_bytes: 0,
            evicted_frames: 0, omitted_dynamic_names: 0,
            last: Vec::new(), seen: Vec::new(), present: Vec::new(), next_present: Vec::new(), serial: 0,
            open: None, frames: VecDeque::new(), words: VecDeque::new(), base: Vec::new(),
            compact_at: COMPACT_AT,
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
        self.serial = self.serial.wrapping_add(1).max(1);
        self.viewport = viewport;
        self.open = Some((t, self.words.len()));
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
        if self.seen[i] == self.serial { return; }
        // On screen last frame: sampled in the frame before this one.
        let was = self.seen[i] != 0 && self.seen[i] == self.serial.wrapping_sub(1);
        self.seen[i] = self.serial;
        self.next_present.push(id);
        let old = self.last[i];
        let mut mask = 0u32;
        for (f, (&o, &n)) in old.iter().zip(&q).enumerate() {
            if !was || o != n { mask |= 1 << f; }
        }
        if mask == 0 { return; }
        self.words.push_back(id << MASK_BITS | mask);
        for (f, &value) in q.iter().enumerate() {
            if mask & (1 << f) != 0 { self.words.push_back(value as u32); }
        }
        self.last[i] = q;
    }

    /// Ends the frame: elements on screen last frame and not this one went away.
    pub(crate) fn end_for(&mut self, writer_id: u64) {
        let Some((t, start)) = self.open.take() else { return };
        for &id in &self.present {
            if self.seen[id as usize] != self.serial {
                self.words.push_back(id << MASK_BITS);
            }
        }
        std::mem::swap(&mut self.present, &mut self.next_present);
        let len = (self.words.len() - start) as u32;
        self.frames.push_back(Mark { t, len });
        self.evict(t);
        if self.names.len() >= self.compact_at {
            self.compact();
            self.compact_at = (self.names.len() * 2).max(COMPACT_AT);
            self.shrink_slack_2x();
        }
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
    ///
    /// Returns `true` if handled (recorded, or skipped while paused), or `false` when the tape
    /// requires a full `begin`/`sample_tagged`/`end_for` pass (before frame 0, after `resume` or
    /// recorder re-attachment, when another window wrote last, or when `viewport` changed).
    pub(crate) fn record_unchanged(&mut self, writer_id: u64, t: f64, viewport: (f32, f32)) -> bool {
        match self.rec {
            RecState::Paused => return true,
            RecState::Synced { writer_id: w, viewport_bits: v }
                if w == writer_id && v == viewport_bits(viewport) && !self.frames.is_empty() => {}
            _ => return false,
        }
        self.viewport = viewport;
        self.frames.push_back(Mark { t, len: 0 });
        self.evict(t);
        if self.names.len() >= self.compact_at {
            self.compact();
            self.compact_at = (self.names.len() * 2).max(COMPACT_AT);
            self.shrink_slack_2x();
        }
        self.sync_gauge();
        true
    }

    /// Records an incremental O(slots) frame when only a known subset of already-present tagged
    /// nodes changed their quantized rect or opacity since the previous frame (no appearances,
    /// disappearances, or writer/viewport changes).
    ///
    /// Each item in `deltas` is `(node_id, q, secure)` in ascending node preorder order, matching
    /// a full `record_rewind` walk. Returns `true` if handled (recorded, or skipped while paused),
    /// or `false` when the tape requires a full `begin`/`sample_tagged`/`end_for` pass (before
    /// frame 0, after `resume` or re-attachment, on writer/viewport change, or when any delta node
    /// is not currently present on the tape).
    pub(crate) fn record_slot_deltas(
        &mut self,
        writer_id: u64,
        t: f64,
        viewport: (f32, f32),
        deltas: &[(u64, Q, bool)],
    ) -> bool {
        match self.rec {
            RecState::Paused => return true,
            RecState::Synced { writer_id: w, viewport_bits: v }
                if w == writer_id && v == viewport_bits(viewport) && !self.frames.is_empty() => {}
            _ => return false,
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
        let start = self.words.len();
        for &(node, q, secure) in deltas {
            let id = self.ids[&node];
            if secure {
                self.scrub_name(id);
            }
            let i = id as usize;
            let old = self.last[i];
            let mut mask = 0u32;
            for (f, (&o, &n)) in old.iter().zip(&q).enumerate() {
                if o != n {
                    mask |= 1 << f;
                }
            }
            if mask == 0 {
                continue;
            }
            self.words.push_back(id << MASK_BITS | mask);
            for (f, &value) in q.iter().enumerate() {
                if mask & (1 << f) != 0 {
                    self.words.push_back(value as u32);
                }
            }
            self.last[i] = q;
        }
        let len = (self.words.len() - start) as u32;
        self.frames.push_back(Mark { t, len });
        self.evict(t);
        if self.names.len() >= self.compact_at {
            self.compact();
            self.compact_at = (self.names.len() * 2).max(COMPACT_AT);
            self.shrink_slack_2x();
        }
        self.sync_gauge();
        true
    }

    fn shrink_slack_2x(&mut self) {
        let ids_cap = self.ids.len().saturating_mul(2).max(32);
        if self.ids.capacity() > ids_cap {
            self.ids.shrink_to(ids_cap);
        }
        shrink_deque_2x(&mut self.words, 256);
        shrink_deque_2x(&mut self.frames, 64);
        shrink_vec_2x(&mut self.present, 32);
        shrink_vec_2x(&mut self.next_present, 32);
        shrink_vec_2x(&mut self.node_ids, 32);
        shrink_vec_2x(&mut self.names, 32);
        shrink_vec_2x(&mut self.static_names, 32);
        shrink_vec_2x(&mut self.last, 32);
        shrink_vec_2x(&mut self.seen, 32);
        shrink_vec_2x(&mut self.base, 32);
    }

    /// Active soft trim: fast O(1) 2× hysteresis capacity shrinking on slack buffers (skipping
    /// O(words) `compact()` during active 120–165 Hz drawing) and syncs `REWIND_GAUGE`.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn trim_unused(&mut self) {
        if self.rec.is_paused() {
            return;
        }
        self.shrink_slack_2x();
        self.sync_gauge();
    }

    /// A window at rest: forgets the elements nothing kept refers to now, not at the next
    /// `compact_at` (each session or terminal opened and closed adds its own, and frames past
    /// the window have gone into the base since), and gives back the space the ring grew to.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn rest(&mut self) {
        if self.rec.is_paused() { return; }
        self.compact();
        self.compact_at = (self.names.len() * 2).max(COMPACT_AT);
        self.ids.shrink_to_fit();
        self.words.shrink_to_fit();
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

    /// Forgets the elements nothing kept refers to: not on screen, with no state before the
    /// oldest kept frame, and in no kept frame. Without it every element a window ever showed
    /// keeps its name and state for good (each session opened and closed adds its own), and
    /// past `max_bytes` those alone evict every frame. The rest are numbered afresh.
    fn compact(&mut self) {
        if self.names.is_empty() {
            self.next_present.clear();
            return;
        }
        let mut keep = vec![false; self.names.len()];
        for &id in &self.present { keep[id as usize] = true; }
        for (k, b) in keep.iter_mut().zip(&self.base) { *k |= b.is_some(); }
        Tape::decode(self.words.make_contiguous(), |id, _, _| keep[id as usize] = true);
        if keep.iter().all(|&k| k) {
            self.next_present.clear();
            return;
        }
        let mut map = vec![u32::MAX; keep.len()];
        let mut next = 0u32;
        for (m, k) in map.iter_mut().zip(&keep) {
            if *k { *m = next; next += 1; }
        }
        retain_by_mask(&mut self.node_ids, &keep);
        retain_by_mask(&mut self.names, &keep);
        retain_by_mask(&mut self.static_names, &keep);
        self.name_bytes = self.names.iter().fold(0u64, |acc, n| acc.saturating_add(n.len() as u64));
        self.name_heap_bytes = self.names.iter().map(TapeName::heap_bytes).sum();
        retain_by_mask(&mut self.last, &keep);
        retain_by_mask(&mut self.seen, &keep);
        retain_by_mask(&mut self.base, &keep);
        self.ids.retain(|_, id| { *id = map[*id as usize]; *id != u32::MAX });
        for id in &mut self.present { *id = map[*id as usize]; }
        self.next_present.clear();
        let words = self.words.make_contiguous();
        let mut k = 0;
        while k < words.len() {
            let mask = words[k] & ((1 << MASK_BITS) - 1);
            words[k] = map[(words[k] >> MASK_BITS) as usize] << MASK_BITS | mask;
            k += 1 + mask.count_ones() as usize;
        }
    }

    fn evict(&mut self, now: f64) {
        while self.frames.len() > 1 && (self.frames[0].t < now - self.window || self.bytes() > self.max_bytes) {
            let Some(mark) = self.frames.pop_front() else { break };
            self.evicted_frames = self.evicted_frames.saturating_add(1);
            let mut k = 0;
            while k < mark.len as usize {
                let head = self.words[k];
                let (id, mask) = ((head >> MASK_BITS) as usize, head & ((1 << MASK_BITS) - 1));
                k += 1;
                if mask == 0 { self.base[id] = None; continue; }
                let mut q = self.base[id].unwrap_or([0; FIELDS]);
                for (f, v) in q.iter_mut().enumerate() {
                    if mask & (1 << f) != 0 { *v = self.words[k] as i32; k += 1; }
                }
                self.base[id] = Some(q);
            }
            self.words.drain(..mark.len as usize);
        }
        // Prevent a single oversized frame from permanently pinning a 2×+ `words` allocation above
        // the tape's byte budget once eviction has brought `words.len()` back under `max_bytes`,
        // while keeping 25% incoming-frame headroom above `cap_ceiling` so steady full-ring frames
        // never oscillate between doubling and shrinking.
        let cap_ceiling = self.max_bytes / std::mem::size_of::<u32>();
        let target_cap = cap_ceiling.saturating_add(cap_ceiling / 4).max(256);
        let slack_trigger = cap_ceiling.saturating_add(cap_ceiling / 2).max(256);
        if self.words.capacity() > slack_trigger && self.words.len() <= cap_ceiling {
            self.words.shrink_to(target_cap);
        }
    }

    /// What the recording holds, roughly: deltas, frame marks, names and per-element state.
    pub(crate) fn bytes(&self) -> usize {
        let name_bytes = usize::try_from(self.name_bytes).unwrap_or(usize::MAX);
        self.words.len().saturating_mul(4)
            .saturating_add(self.frames.len().saturating_mul(std::mem::size_of::<Mark>()))
            .saturating_add(name_bytes)
            .saturating_add(self.node_ids.len().saturating_mul(std::mem::size_of::<u64>()))
            .saturating_add(self.static_names.len())
            .saturating_add(
                self.names
                    .len()
                    .saturating_mul(std::mem::size_of::<TapeName>() + 2 * std::mem::size_of::<Q>() + 16),
            )
    }

    /// Estimated retained Rust-heap capacity of this tape in bytes (O(1), for `procwatch::Gauge::heap`).
    ///
    /// Uses exact `.capacity() * size_of::<T>()` for contiguous buffers and interned string buffers,
    /// plus hashbrown's physical bucket-table estimate (`buckets * (size_of::<(u64, u32)>() + 1) + 16`)
    /// for `ids`.
    pub(crate) fn heap_bytes(&self) -> usize {
        let id_cap = self.ids.capacity();
        let id_buckets = if id_cap == 0 {
            0
        } else if id_cap < 8 {
            (id_cap + 1).next_power_of_two()
        } else {
            (id_cap.saturating_mul(8) / 7).next_power_of_two()
        };
        let ids_bytes = if id_buckets == 0 {
            0
        } else {
            id_buckets
                .saturating_mul(std::mem::size_of::<(u64, u32)>() + 1)
                .saturating_add(16)
        };
        self.words
            .capacity()
            .saturating_mul(std::mem::size_of::<u32>())
            .saturating_add(self.frames.capacity().saturating_mul(std::mem::size_of::<Mark>()))
            .saturating_add(self.name_heap_bytes)
            .saturating_add(self.names.capacity().saturating_mul(std::mem::size_of::<TapeName>()))
            .saturating_add(self.node_ids.capacity().saturating_mul(std::mem::size_of::<u64>()))
            .saturating_add(self.static_names.capacity().saturating_mul(std::mem::size_of::<bool>()))
            .saturating_add(self.last.capacity().saturating_mul(std::mem::size_of::<Q>()))
            .saturating_add(self.seen.capacity().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(self.base.capacity().saturating_mul(std::mem::size_of::<Option<Q>>()))
            .saturating_add(self.present.capacity().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(self.next_present.capacity().saturating_mul(std::mem::size_of::<u32>()))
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
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.lease.bytes()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn name_heap_bytes(&self) -> usize {
        self.name_heap_bytes
    }

    /// Decodes a frame's words into `(id, mask, values)` deltas.
    pub(crate) fn decode(words: &[u32], mut each: impl FnMut(u32, u32, &Q)) {
        let mut k = 0;
        while k < words.len() {
            let head = words[k];
            let (id, mask) = (head >> MASK_BITS, head & ((1 << MASK_BITS) - 1));
            k += 1;
            let mut q = [0; FIELDS];
            for (f, v) in q.iter_mut().enumerate() {
                if mask & (1 << f) != 0 { *v = words[k] as i32; k += 1; }
            }
            each(id, mask, &q);
        }
    }
}
