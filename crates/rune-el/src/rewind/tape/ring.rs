//! Segmented `16 KiB`-chunk zigzag-LEB128 delta ring, `8 B` [`Mark`], and sparse-anchor
//! [`FrameClock`] for live [`Tape`](super::Tape) frames.
//!
//! Storing per-frame deltas in fixed `16 KiB` heap chunks avoids `VecDeque`'s power-of-two
//! multi-megabyte capacity jumps and `make_contiguous()` memmoves, while letting eviction release
//! drained chunks immediately as frames age out of the retention window.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use super::name::shrink_deque_hysteresis;
use super::{FIELDS, MASK_BITS, Q};

/// Backing size of each segmented delta chunk (`16 KiB`).
#[doc(hidden)] pub const CHUNK_SIZE: usize = 16 * 1024;
const _: () = assert!(CHUNK_SIZE <= u16::MAX as usize);

/// Bitmask covering the low [`MASK_BITS`] field-presence bits in an entry header.
const MASK_BITS_MASK: u64 = (1u64 << MASK_BITS) - 1;

/// Maximum encoded bytes for a single element delta entry:
/// up to 6 bytes for the 37-bit `(u64::from(id) << 5) | mask` header plus up to 5 bytes per
/// zigzag-LEB128 `i32` field delta across all [`FIELDS`] fields.
const MAX_ENTRY_BYTES: usize = 6 + FIELDS * 5;
const _: () = assert!(CHUNK_SIZE > MAX_ENTRY_BYTES);

/// Packed `8 B` frame metadata anchored by [`FrameClock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Mark {
    /// Microseconds elapsed since the previous kept frame (`0` for the oldest kept frame or an
    /// explicitly anchored frame in [`FrameClock::anchors`]).
    pub dt_us: u32,
    /// Encoded delta bytes this frame occupies in [`Tape::ring`](super::Tape::ring).
    pub byte_len: u32,
}

const _: () = assert!(std::mem::size_of::<Mark>() == 8);

/// Outcome of computing a frame's microsecond delta from the latest anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkStep {
    /// Append a frame `dt_us` microseconds after the previous kept frame.
    Delta(u32),
    /// Record an explicit absolute-time anchor `(seq, t)` with `dt_us = 0` (backwards clock,
    /// pause exceeding `u32::MAX` µs, or non-finite timestamp).
    Anchor,
}

#[inline]
fn compute_mark_step(last_anchor_t: f64, since_anchor_us: u64, t: f64) -> MarkStep {
    let elapsed_s = t - last_anchor_t;
    if !elapsed_s.is_finite() {
        return MarkStep::Anchor;
    }
    let target_us = (elapsed_s * 1_000_000.0).round();
    let delta_us = target_us - (since_anchor_us as f64);
    if !delta_us.is_finite() || delta_us > f64::from(u32::MAX) {
        MarkStep::Anchor
    } else if delta_us <= 0.0 {
        // Clamp duplicate timestamps and sub-10 us quantization jitter to 0; genuine backwards
        // clock jumps are folded into `base` by `Tape::push_frame` before calling `push`.
        MarkStep::Delta(0)
    } else {
        MarkStep::Delta(delta_us as u32)
    }
}

/// Sparse-anchor microsecond timeline paired with [`Tape::frames`](super::Tape::frames).
///
/// Monotonic recordings with inter-frame gaps `<= u32::MAX` µs (~4,294.96 s) keep `anchors` empty
/// (`0 B` overhead) and pay only `8 B` per frame in [`Mark`]. Backwards clock jumps, pauses longer
/// than `u32::MAX` µs, and non-finite timestamps record a single `(seq, t)` anchor so timestamps
/// never freeze, saturate, or cause premature eviction.
#[derive(Default)]
#[doc(hidden)] pub struct FrameClock {
    /// Window-clock timestamp (seconds) of the oldest kept frame (`front_seq`).
    pub base_t: f64,
    /// Timestamp of the latest anchor (`anchors.back()`, or `base_t` when `anchors` is empty).
    last_anchor_t: f64,
    /// Cumulative `Mark::dt_us` microseconds elapsed since `last_anchor_t`.
    since_anchor_us: u64,
    /// Sequence number of the oldest kept frame (`frames[0]`).
    front_seq: u64,
    /// Next sequence number to assign on push (`next_seq - front_seq == frames.len()`).
    next_seq: u64,
    /// Sparse `(seq, abs_t)` anchors for kept frames with `front_seq < seq < next_seq`.
    anchors: VecDeque<(u64, f64)>,
}

impl FrameClock {
    /// Reconstructed finite timestamp (seconds) of the newest kept frame.
    #[inline]
    #[doc(hidden)] pub fn last_time(&self) -> f64 {
        self.last_anchor_t + (self.since_anchor_us as f64) / 1_000_000.0
    }

    /// Sanitizes non-finite timestamps at ingestion (`0.0` when empty, `last_time()` otherwise)
    /// so `base_t` and `anchors` never store `NaN` or `Inf`.
    #[inline]
    #[doc(hidden)] pub fn sanitize(&self, t: f64, frames_empty: bool) -> f64 {
        if t.is_finite() {
            t
        } else if frames_empty {
            0.0
        } else {
            self.last_time()
        }
    }

    /// Records timestamp `t` for a newly pushed frame and returns the `dt_us` value for its [`Mark`].
    #[doc(hidden)] pub fn push(&mut self, t: f64, frames_empty: bool) -> u32 {
        let t = self.sanitize(t, frames_empty);
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        if frames_empty {
            self.front_seq = seq;
            self.base_t = t;
            self.last_anchor_t = t;
            self.since_anchor_us = 0;
            self.anchors.clear();
            return 0;
        }
        match compute_mark_step(self.last_anchor_t, self.since_anchor_us, t) {
            MarkStep::Delta(dt_us) => {
                self.since_anchor_us = self.since_anchor_us.saturating_add(u64::from(dt_us));
                dt_us
            }
            MarkStep::Anchor => {
                self.anchors.push_back((seq, t));
                self.last_anchor_t = t;
                self.since_anchor_us = 0;
                0
            }
        }
    }

    /// Advances the timeline after popping the oldest [`Mark`] from `frames`.
    #[doc(hidden)] pub fn on_pop_front(&mut self, next_front: Option<&mut Mark>) {
        self.front_seq = self.front_seq.wrapping_add(1);
        while self
            .anchors
            .front()
            .is_some_and(|&(s, _)| s < self.front_seq)
        {
            self.anchors.pop_front();
        }
        let Some(front) = next_front else {
            self.anchors.clear();
            self.since_anchor_us = 0;
            return;
        };
        if self
            .anchors
            .front()
            .is_some_and(|&(s, _)| s == self.front_seq)
        {
            let (_, anchor_t) = self.anchors.pop_front().expect("checked front anchor");
            self.base_t = anchor_t;
            front.dt_us = 0;
        } else {
            let dt = front.dt_us;
            front.dt_us = 0;
            self.base_t += f64::from(dt) / 1_000_000.0;
            if self.anchors.is_empty() {
                self.last_anchor_t = self.base_t;
                self.since_anchor_us = self.since_anchor_us.saturating_sub(u64::from(dt));
            }
        }
    }

    /// Reconstructs per-frame `f64` timestamps in seconds for every kept [`Mark`].
    #[doc(hidden)] pub fn reconstruct_times(&self, frames: &VecDeque<Mark>) -> Vec<f64> {
        let mut times = Vec::with_capacity(frames.len());
        let mut anchor_idx = 0usize;
        let mut cur_anchor_t = self.base_t;
        let mut acc_us = 0u64;
        for (k, mark) in frames.iter().enumerate() {
            let seq = self.front_seq.wrapping_add(k as u64);
            if let Some(&(a_seq, a_t)) = self.anchors.get(anchor_idx)
                && a_seq == seq
            {
                cur_anchor_t = a_t;
                acc_us = 0;
                anchor_idx += 1;
                times.push(a_t);
            } else {
                acc_us = acc_us.saturating_add(u64::from(mark.dt_us));
                times.push(cur_anchor_t + (acc_us as f64) / 1_000_000.0);
            }
        }
        times
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn anchor_count(&self) -> usize {
        self.anchors.len()
    }

    #[inline]
    #[doc(hidden)] pub fn bytes(&self) -> usize {
        self.anchors
            .len()
            .saturating_mul(std::mem::size_of::<(u64, f64)>())
    }

    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        self.anchors
            .capacity()
            .saturating_mul(std::mem::size_of::<(u64, f64)>())
    }

    #[doc(hidden)] pub fn shrink_slack(&mut self) {
        let len = self.anchors.len();
        let trigger = len.saturating_add(len / 2);
        if self.anchors.capacity() > trigger {
            let target = len.saturating_add(len / 4);
            self.anchors.shrink_to(target);
        }
    }

    /// Budget-pressure shrink with `2x` hysteresis (floor `4`), leaving `1.25x` growth headroom.
    #[doc(hidden)] pub fn shrink_hysteresis(&mut self) {
        shrink_deque_hysteresis(&mut self.anchors, 4);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn shrink_to_fit(&mut self) {
        self.anchors.shrink_to_fit();
    }
}

/// Zigzag-encodes a signed 32-bit delta so small magnitudes of either sign use small unsigned
/// varints (`0 -> 0`, `-1 -> 1`, `1 -> 2`, `-2 -> 3`, ..., `i32::MIN -> u32::MAX`).
#[inline]
#[doc(hidden)] pub fn zigzag_encode(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

/// Inverse of [`zigzag_encode`]: exact bit-for-bit round-trip across the entire `i32` domain.
#[inline]
#[doc(hidden)] pub fn zigzag_decode(z: u32) -> i32 {
    ((z >> 1) ^ (z & 1).wrapping_neg()) as i32
}

#[inline]
fn encode_varint_into(mut v: u64, out: &mut [u8], mut pos: usize) -> usize {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out[pos] = byte;
            return pos + 1;
        }
        out[pos] = byte | 0x80;
        pos += 1;
    }
}

#[inline]
fn decode_varint_u64(
    remaining: &mut usize,
    mut next_byte: impl FnMut() -> Option<u8>,
) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
    while *remaining > 0 {
        let b = next_byte()?;
        *remaining -= 1;
        if shift < 64 {
            value |= u64::from(b & 0x7F) << shift;
        }
        if b & 0x80 == 0 {
            return Some(value);
        }
        shift = shift.saturating_add(7);
    }
    None
}

#[inline]
fn decode_varint_u32(
    remaining: &mut usize,
    mut next_byte: impl FnMut() -> Option<u8>,
) -> Option<u32> {
    let mut value = 0u32;
    let mut shift = 0u32;
    while *remaining > 0 {
        let b = next_byte()?;
        *remaining -= 1;
        if shift < 32 {
            value |= u32::from(b & 0x7F) << shift;
        }
        if b & 0x80 == 0 {
            return Some(value);
        }
        shift = shift.saturating_add(7);
    }
    None
}

/// One heap-allocated `16 KiB` byte segment with read/write cursors (`0 <= read < write <= CHUNK_SIZE`
/// for every chunk kept inside [`DeltaRing`]).
struct Chunk {
    buf: Box<[u8; CHUNK_SIZE]>,
    read: u16,
    write: u16,
}

impl Chunk {
    fn new() -> Self {
        // Allocate directly on the heap via `vec!` to avoid a 16 KiB stack temporary in debug
        // builds or small-stack targets.
        let buf: Box<[u8; CHUNK_SIZE]> = vec![0u8; CHUNK_SIZE]
            .into_boxed_slice()
            .try_into()
            .expect("chunk length matches CHUNK_SIZE");
        Self {
            buf,
            read: 0,
            write: 0,
        }
    }
}

/// Segmented byte FIFO holding LEB128/zigzag-encoded per-frame element deltas.
///
/// Invariant: every [`Chunk`] in `chunks` is non-empty (`chunk.read < chunk.write`), so draining
/// the last byte of a chunk releases its `16 KiB` heap buffer immediately.
#[derive(Default)]
#[doc(hidden)] pub struct DeltaRing {
    chunks: VecDeque<Chunk>,
    len: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    chunk_allocs: u64,
}

impl DeltaRing {
    #[doc(hidden)] pub fn new() -> Self {
        Self::default()
    }

    /// Total live encoded bytes currently stored in the ring.
    #[inline]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the ring currently holds zero encoded bytes.
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Number of allocated `16 KiB` chunks currently held by the ring.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Number of fresh `16 KiB` chunks allocated by this ring (reset on [`Self::remap_ids`]).
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn chunk_allocs(&self) -> u64 {
        self.chunk_allocs
    }

    /// Exact Rust-heap bytes owned by the ring: all live `16 KiB` chunk buffers plus the chunk
    /// descriptor `VecDeque` backing allocation.
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        self.chunks.len().saturating_mul(CHUNK_SIZE).saturating_add(
            self.chunks
                .capacity()
                .saturating_mul(std::mem::size_of::<Chunk>()),
        )
    }

    /// Tightens slack capacity on the chunk descriptor `VecDeque` (`1.5×` trigger / `1.25×` target).
    #[doc(hidden)] pub fn shrink_chunk_table(&mut self) {
        let len = self.chunks.len();
        let trigger = len.saturating_add(len / 2).max(4);
        if self.chunks.capacity() > trigger {
            let target = len.saturating_add(len / 4).max(4);
            self.chunks.shrink_to(target);
        }
    }

    /// Budget-pressure shrink of the chunk descriptor `VecDeque` with `2x` hysteresis (floor `4`),
    /// leaving `1.25x` growth headroom.
    #[doc(hidden)] pub fn shrink_chunk_table_hysteresis(&mut self) {
        shrink_deque_hysteresis(&mut self.chunks, 4);
    }

    /// Shrinks the chunk descriptor `VecDeque` to fit when the window is at rest.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn shrink_to_fit(&mut self) {
        self.chunks.shrink_to_fit();
    }

    /// Rolls back trailing bytes appended past `target_len`, freeing any emptied tail chunks and
    /// preserving the non-empty chunk invariant (`read < write`).
    #[doc(hidden)] pub fn truncate_tail(&mut self, target_len: usize) {
        let mut drop_bytes = self.len.saturating_sub(target_len);
        while drop_bytes > 0 {
            let Some(back) = self.chunks.back_mut() else {
                break;
            };
            let live = usize::from(back.write - back.read);
            if drop_bytes >= live {
                drop_bytes -= live;
                self.len -= live;
                self.chunks.pop_back();
            } else {
                back.write -= drop_bytes as u16;
                self.len -= drop_bytes;
                break;
            }
        }
    }

    /// Computes changed fields between `prev` and `next` (or all fields when `force_all` is true,
    /// e.g. on element appearance) and appends the encoded delta entry. Returns `true` when an
    /// entry was written.
    #[inline]
    #[doc(hidden)] pub fn push_q_delta(&mut self, id: u32, prev: Q, next: Q, force_all: bool) -> bool {
        let mut mask = 0u32;
        let mut deltas = [0i32; FIELDS];
        for f in 0..FIELDS {
            if force_all || prev[f] != next[f] {
                mask |= 1 << f;
                deltas[f] = next[f].wrapping_sub(prev[f]);
            }
        }
        if mask == 0 {
            return false;
        }
        self.push_entry(id, mask, &deltas);
        true
    }

    /// Encodes one element delta entry `(id, mask, deltas)` and appends it to the ring.
    ///
    /// When `mask == 0`, only the header varint is written (element disappeared). Otherwise, each
    /// field `f` whose bit is set in `mask` writes `deltas[f]` as a zigzag-LEB128 `i32` delta.
    #[inline]
    #[doc(hidden)] pub fn push_entry(&mut self, id: u32, mask: u32, deltas: &Q) {
        let mut buf = [0u8; MAX_ENTRY_BYTES];
        let n = Self::encode_entry(id, mask, deltas, &mut buf);
        self.push_bytes(&buf[..n], None);
    }

    #[inline]
    fn encode_entry(id: u32, mask: u32, deltas: &Q, buf: &mut [u8; MAX_ENTRY_BYTES]) -> usize {
        let head = (u64::from(id) << MASK_BITS) | u64::from(mask & MASK_BITS_MASK as u32);
        let mut n = encode_varint_into(head, buf, 0);
        if mask != 0 {
            for (f, &delta) in deltas.iter().enumerate() {
                if mask & (1 << f) != 0 {
                    n = encode_varint_into(u64::from(zigzag_encode(delta)), buf, n);
                }
            }
        }
        n
    }

    fn push_bytes(&mut self, mut src: &[u8], mut spare: Option<&mut [Option<Chunk>; 2]>) {
        while !src.is_empty() {
            let need_chunk = self
                .chunks
                .back()
                .is_none_or(|c| usize::from(c.write) == CHUNK_SIZE);
            if need_chunk {
                let chunk = spare
                    .as_deref_mut()
                    .and_then(|slots| slots.iter_mut().rev().find_map(Option::take))
                    .unwrap_or_else(|| {
                        #[cfg(any(test, feature = "test-helpers"))]
                        {
                            self.chunk_allocs += 1;
                        }
                        Chunk::new()
                    });
                self.chunks.push_back(chunk);
            }
            let chunk = self.chunks.back_mut().expect("chunk just pushed");
            let w = usize::from(chunk.write);
            let take = src.len().min(CHUNK_SIZE - w);
            // Overwrite `w..w + take` before advancing `write` so recycled chunks never expose
            // stale bytes.
            chunk.buf[w..w + take].copy_from_slice(&src[..take]);
            chunk.write = (w + take) as u16;
            self.len += take;
            src = &src[take..];
        }
    }

    #[inline]
    fn pop_byte_inner(&mut self, spare: Option<&mut [Option<Chunk>; 2]>) -> Option<u8> {
        let front = self.chunks.front_mut()?;
        let r = usize::from(front.read);
        let b = front.buf[r];
        front.read = (r + 1) as u16;
        self.len -= 1;
        if front.read == front.write {
            if let Some(mut chunk) = self.chunks.pop_front()
                && let Some(slots) = spare
                && let Some(empty) = slots.iter_mut().find(|s| s.is_none())
            {
                chunk.read = 0;
                chunk.write = 0;
                *empty = Some(chunk);
            }
        }
        Some(b)
    }

    /// Consumes and decodes `byte_len` bytes from the front of the ring, invoking `on_entry` for
    /// each `(id, mask, deltas)` entry and immediately releasing every drained `16 KiB` chunk.
    #[doc(hidden)] pub fn drain_decode_prefix(
        &mut self,
        byte_len: usize,
        mut on_entry: impl FnMut(u32, u32, &Q),
    ) {
        self.drain_decode_prefix_inner(byte_len, None, |id, mask, deltas, _| {
            on_entry(id, mask, deltas);
        });
    }

    fn drain_decode_prefix_inner(
        &mut self,
        byte_len: usize,
        mut spare: Option<&mut [Option<Chunk>; 2]>,
        mut on_entry: impl FnMut(u32, u32, &Q, Option<&mut [Option<Chunk>; 2]>),
    ) {
        let mut remaining = byte_len.min(self.len);
        while remaining > 0 {
            let Some(head) =
                decode_varint_u64(&mut remaining, || self.pop_byte_inner(spare.as_deref_mut()))
            else {
                break;
            };
            let id = (head >> MASK_BITS) as u32;
            let mask = (head & MASK_BITS_MASK) as u32;
            let mut deltas = [0i32; FIELDS];
            if mask != 0 {
                for (f, slot) in deltas.iter_mut().enumerate() {
                    if mask & (1 << f) != 0 {
                        let Some(z) = decode_varint_u32(&mut remaining, || {
                            self.pop_byte_inner(spare.as_deref_mut())
                        }) else {
                            return;
                        };
                        *slot = zigzag_decode(z);
                    }
                }
            }
            on_entry(id, mask, &deltas, spare.as_deref_mut());
        }
    }

    /// Drains one evicted frame's `byte_len` bytes into `base`, updating `live_base_count` and
    /// `ring_refs` in O(1) per entry, invoking `on_unreferenced(id)` whenever a disappearance entry
    /// (`mask == 0`) drops `ring_refs[id]` to `0`, and releasing emptied `16 KiB` chunks
    /// immediately.
    #[doc(hidden)] pub fn drain_frame_into_base(
        &mut self,
        byte_len: usize,
        base: &mut [Option<Q>],
        live_base_count: &mut usize,
        ring_refs: &mut [u32],
        mut on_unreferenced: impl FnMut(u32),
    ) {
        self.drain_decode_prefix(byte_len, |id, mask, deltas| {
            let i = id as usize;
            let r = &mut ring_refs[i];
            debug_assert!(*r > 0, "ring_refs underflow for slot {id}");
            if *r != u32::MAX {
                *r -= 1;
            }
            let unreferenced = *r == 0;
            if mask == 0 {
                if base[i].take().is_some() {
                    *live_base_count -= 1;
                }
                if unreferenced {
                    on_unreferenced(id);
                }
                return;
            }
            let was_some = base[i].is_some();
            let mut q = base[i].unwrap_or([0; FIELDS]);
            for f in 0..FIELDS {
                if mask & (1 << f) != 0 {
                    q[f] = q[f].wrapping_add(deltas[f]);
                }
            }
            base[i] = Some(q);
            if !was_some {
                *live_base_count += 1;
            }
        });
    }

    /// Rebuilds per-slot entry counts across all committed frames in `frames` (cold rollback path).
    pub(super) fn count_live_refs(&self, frames: &VecDeque<Mark>, ring_refs: &mut [u32]) {
        let mut cursor = self.cursor();
        for mark in frames {
            cursor.decode_frame(mark.byte_len as usize, |id, _, _| {
                let r = &mut ring_refs[id as usize];
                *r = r.saturating_add(1);
            });
        }
    }

    /// Marks every element ID referenced by any kept frame in `frames`.
    #[doc(hidden)] pub fn mark_live_ids(&self, frames: &VecDeque<Mark>, keep: &mut [bool]) {
        let mut cursor = self.cursor();
        for mark in frames {
            cursor.decode_frame(mark.byte_len as usize, |id, _, _| {
                keep[id as usize] = true;
            });
        }
    }

    /// Stream-rewrites the ring frame-by-frame with compacted IDs (`map[id] <= id`), updating each
    /// [`Mark::byte_len`] and recycling drained `16 KiB` source chunks through a two-slot stack
    /// cache (at most 1 fresh `Chunk::new()` allocation; peak overhead `<= 1` chunk since
    /// `map[id] <= id` and `CHUNK_SIZE > MAX_ENTRY_BYTES`).
    #[doc(hidden)] pub fn remap_ids(&mut self, frames: &mut VecDeque<Mark>, map: &[u32]) {
        if self.is_empty() {
            debug_assert!(frames.iter().all(|m| m.byte_len == 0));
            #[cfg(any(test, feature = "test-helpers"))]
            {
                self.chunk_allocs = 0;
            }
            return;
        }
        let mut old = std::mem::take(self);
        let mut rebuilt = DeltaRing {
            chunks: VecDeque::with_capacity(old.chunks.len()),
            len: 0,
            #[cfg(any(test, feature = "test-helpers"))]
            chunk_allocs: 0,
        };
        let mut spare: [Option<Chunk>; 2] = [None, None];
        let mut buf = [0u8; MAX_ENTRY_BYTES];
        for mark in frames.iter_mut() {
            let start = rebuilt.len();
            old.drain_decode_prefix_inner(
                mark.byte_len as usize,
                Some(&mut spare),
                |id, mask, deltas, spare| {
                    let new_id = map[id as usize];
                    debug_assert_ne!(new_id, u32::MAX);
                    let n = Self::encode_entry(new_id, mask, deltas, &mut buf);
                    rebuilt.push_bytes(&buf[..n], spare);
                },
            );
            mark.byte_len = u32::try_from(rebuilt.len() - start)
                .expect("compacted frame byte length cannot exceed original u32 limit");
        }
        debug_assert!(old.is_empty());
        *self = rebuilt;
    }

    /// Returns a non-consuming sequential cursor starting at the oldest byte in the ring.
    #[doc(hidden)] pub fn cursor(&self) -> RingCursor<'_> {
        let offset = self.chunks.front().map_or(0, |c| usize::from(c.read));
        RingCursor {
            chunks: &self.chunks,
            chunk_idx: 0,
            offset,
        }
    }
}

/// Non-consuming sequential decoder over a [`DeltaRing`], crossing `16 KiB` chunk boundaries
/// without copying or making the ring contiguous.
#[doc(hidden)] pub struct RingCursor<'a> {
    chunks: &'a VecDeque<Chunk>,
    chunk_idx: usize,
    offset: usize,
}

impl RingCursor<'_> {
    #[inline]
    fn next_byte(&mut self) -> Option<u8> {
        let chunk = self.chunks.get(self.chunk_idx)?;
        let b = chunk.buf[self.offset];
        self.offset += 1;
        if self.offset >= usize::from(chunk.write) {
            self.chunk_idx += 1;
            self.offset = self
                .chunks
                .get(self.chunk_idx)
                .map_or(0, |c| usize::from(c.read));
        }
        Some(b)
    }

    /// Decodes one frame's `byte_len` bytes, invoking `on_entry` for each `(id, mask, deltas)`.
    #[doc(hidden)] pub fn decode_frame(&mut self, byte_len: usize, mut on_entry: impl FnMut(u32, u32, &Q)) {
        let mut remaining = byte_len;
        while remaining > 0 {
            let Some(head) = decode_varint_u64(&mut remaining, || self.next_byte()) else {
                break;
            };
            let id = (head >> MASK_BITS) as u32;
            let mask = (head & MASK_BITS_MASK) as u32;
            let mut deltas = [0i32; FIELDS];
            if mask != 0 {
                for (f, slot) in deltas.iter_mut().enumerate() {
                    if mask & (1 << f) != 0 {
                        let Some(z) = decode_varint_u32(&mut remaining, || self.next_byte()) else {
                            return;
                        };
                        *slot = zigzag_decode(z);
                    }
                }
            }
            on_entry(id, mask, &deltas);
        }
    }
}

/// Decodes a frozen [`Clip`](crate::rewind::Clip) frame's expanded absolute words into
/// `(id, mask, values)` entries.
#[doc(hidden)] pub fn decode_words(words: &[u32], mut each: impl FnMut(u32, u32, &Q)) {
    let mut k = 0;
    while k < words.len() {
        let head = words[k];
        let (id, mask) = (head >> MASK_BITS, head & ((1 << MASK_BITS) - 1));
        k += 1;
        let mut q = [0; FIELDS];
        for (f, v) in q.iter_mut().enumerate() {
            if mask & (1 << f) != 0 {
                *v = words[k] as i32;
                k += 1;
            }
        }
        each(id, mask, &q);
    }
}
