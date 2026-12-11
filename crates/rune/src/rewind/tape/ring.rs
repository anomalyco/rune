//! Segmented `16 KiB`-chunk zigzag-LEB128 delta ring and `8 B` [`Mark`] for live
//! [`Tape`](super::Tape) frames.
//!
//! Storing per-frame deltas in fixed `16 KiB` heap chunks avoids `VecDeque`'s power-of-two
//! multi-megabyte capacity jumps and `make_contiguous()` memmoves, while letting eviction release
//! drained chunks immediately as frames age out of the retention window.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use super::{FIELDS, MASK_BITS, Q};

/// Backing size of each segmented delta chunk (`16 KiB`).
pub(crate) const CHUNK_SIZE: usize = 16 * 1024;
const _: () = assert!(CHUNK_SIZE <= u16::MAX as usize);

/// Bitmask covering the low [`MASK_BITS`] field-presence bits in an entry header.
const MASK_BITS_MASK: u64 = (1u64 << MASK_BITS) - 1;

/// Maximum encoded bytes for a single element delta entry:
/// up to 6 bytes for the 37-bit `(u64::from(id) << 5) | mask` header plus up to 5 bytes per
/// zigzag-LEB128 `i32` field delta across all [`FIELDS`] fields.
const MAX_ENTRY_BYTES: usize = 6 + FIELDS * 5;

/// Packed `8 B` frame metadata anchored by [`Tape::base_t`](super::Tape::base_t).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mark {
    /// Microseconds elapsed since the previous kept frame (`0` for the oldest kept frame, anchored
    /// by [`Tape::base_t`](super::Tape::base_t)).
    pub dt_us: u32,
    /// Encoded delta bytes this frame occupies in [`Tape::ring`](super::Tape::ring).
    pub byte_len: u32,
}

const _: () = assert!(std::mem::size_of::<Mark>() == 8);

/// Outcome of computing a frame's microsecond delta from `base_t` + `last_us`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MarkStep {
    /// Append a frame `dt_us` microseconds after the previous kept frame.
    Delta(u32),
    /// The inter-frame gap exceeds `u32::MAX` µs AND exceeds `window`, so every previously kept
    /// frame has already expired; fold all prior frames into `base` and rebase `base_t` to `t`.
    RebaseExpired,
}

/// Computes the `u32` microsecond step for a new frame at timestamp `t`, keeping cumulative
/// quantization drift bounded to `<= 0.5 µs` and handling pauses longer than `u32::MAX` µs
/// (~4,294.96 s) without overflow.
#[inline]
pub(crate) fn compute_mark_step(base_t: f64, last_us: u64, t: f64, window: f64) -> MarkStep {
    let elapsed_s = t - base_t;
    if !elapsed_s.is_finite() || elapsed_s <= 0.0 {
        return MarkStep::Delta(0);
    }
    let target_us = (elapsed_s * 1_000_000.0).round();
    let delta_us = target_us - (last_us as f64);
    if delta_us <= 0.0 {
        MarkStep::Delta(0)
    } else if delta_us > f64::from(u32::MAX) {
        let last_elapsed_s = (last_us as f64) * 1e-6;
        if elapsed_s - last_elapsed_s > window {
            MarkStep::RebaseExpired
        } else {
            MarkStep::Delta(u32::MAX)
        }
    } else {
        MarkStep::Delta(delta_us as u32)
    }
}

/// Zigzag-encodes a signed 32-bit delta so small magnitudes of either sign use small unsigned
/// varints (`0 -> 0`, `-1 -> 1`, `1 -> 2`, `-2 -> 3`, ..., `i32::MIN -> u32::MAX`).
#[inline]
pub(crate) fn zigzag_encode(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

/// Inverse of [`zigzag_encode`]: exact bit-for-bit round-trip across the entire `i32` domain.
#[inline]
pub(crate) fn zigzag_decode(z: u32) -> i32 {
    ((z >> 1) ^ (z & 1).wrapping_neg()) as i32
}

#[inline]
fn encode_varint_u32_into(mut v: u32, out: &mut [u8], mut pos: usize) -> usize {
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
fn encode_varint_u64_into(mut v: u64, out: &mut [u8], mut pos: usize) -> usize {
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
pub(crate) struct DeltaRing {
    chunks: VecDeque<Chunk>,
    len: usize,
}

impl DeltaRing {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Total live encoded bytes currently stored in the ring.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Whether the ring currently holds zero encoded bytes.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Number of allocated `16 KiB` chunks currently held by the ring.
    #[cfg(test)]
    #[inline]
    pub(crate) fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Exact Rust-heap bytes owned by the ring: all live `16 KiB` chunk buffers plus the chunk
    /// descriptor `VecDeque` backing allocation.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.chunks.len().saturating_mul(CHUNK_SIZE).saturating_add(
            self.chunks
                .capacity()
                .saturating_mul(std::mem::size_of::<Chunk>()),
        )
    }

    /// Tightens slack capacity on the chunk descriptor `VecDeque` (`1.5×` trigger / `1.25×` target).
    pub(crate) fn shrink_chunk_table(&mut self) {
        let len = self.chunks.len();
        let trigger = len.saturating_add(len / 2).max(4);
        if self.chunks.capacity() > trigger {
            let target = len.saturating_add(len / 4).max(4);
            self.chunks.shrink_to(target);
        }
    }

    /// Shrinks the chunk descriptor `VecDeque` to fit when the window is at rest.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn shrink_to_fit(&mut self) {
        self.chunks.shrink_to_fit();
    }

    /// Computes changed fields between `prev` and `next` (or all fields when `force_all` is true,
    /// e.g. on element appearance) and appends the encoded delta entry. Returns `true` when an
    /// entry was written.
    #[inline]
    pub(crate) fn push_q_delta(&mut self, id: u32, prev: Q, next: Q, force_all: bool) -> bool {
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
    pub(crate) fn push_entry(&mut self, id: u32, mask: u32, deltas: &Q) {
        let mut buf = [0u8; MAX_ENTRY_BYTES];
        let head = (u64::from(id) << MASK_BITS) | u64::from(mask & MASK_BITS_MASK as u32);
        let mut n = encode_varint_u64_into(head, &mut buf, 0);
        if mask != 0 {
            for (f, &delta) in deltas.iter().enumerate() {
                if mask & (1 << f) != 0 {
                    n = encode_varint_u32_into(zigzag_encode(delta), &mut buf, n);
                }
            }
        }
        self.push_bytes(&buf[..n]);
    }

    fn push_bytes(&mut self, mut src: &[u8]) {
        while !src.is_empty() {
            let need_chunk = self
                .chunks
                .back()
                .is_none_or(|c| usize::from(c.write) == CHUNK_SIZE);
            if need_chunk {
                self.chunks.push_back(Chunk::new());
            }
            let chunk = self.chunks.back_mut().expect("chunk just pushed");
            let w = usize::from(chunk.write);
            let take = src.len().min(CHUNK_SIZE - w);
            chunk.buf[w..w + take].copy_from_slice(&src[..take]);
            chunk.write = (w + take) as u16;
            self.len += take;
            src = &src[take..];
        }
    }

    #[inline]
    fn pop_byte(&mut self) -> Option<u8> {
        let front = self.chunks.front_mut()?;
        let r = usize::from(front.read);
        let b = front.buf[r];
        front.read = (r + 1) as u16;
        self.len -= 1;
        if front.read == front.write {
            self.chunks.pop_front();
        }
        Some(b)
    }

    /// Consumes and decodes `byte_len` bytes from the front of the ring, invoking `on_entry` for
    /// each `(id, mask, deltas)` entry and immediately releasing every drained `16 KiB` chunk.
    pub(crate) fn drain_decode_prefix(
        &mut self,
        byte_len: usize,
        mut on_entry: impl FnMut(u32, u32, &Q),
    ) {
        let mut remaining = byte_len.min(self.len);
        while remaining > 0 {
            let Some(head) = decode_varint_u64(&mut remaining, || self.pop_byte()) else {
                break;
            };
            let id = (head >> MASK_BITS) as u32;
            let mask = (head & MASK_BITS_MASK) as u32;
            let mut deltas = [0i32; FIELDS];
            if mask != 0 {
                for (f, slot) in deltas.iter_mut().enumerate() {
                    if mask & (1 << f) != 0 {
                        let Some(z) = decode_varint_u32(&mut remaining, || self.pop_byte()) else {
                            return;
                        };
                        *slot = zigzag_decode(z);
                    }
                }
            }
            on_entry(id, mask, &deltas);
        }
    }

    /// Drains one evicted frame's `byte_len` bytes into `base`, updating `live_base_count` in O(1)
    /// per state transition and releasing any emptied `16 KiB` chunks immediately.
    pub(crate) fn drain_frame_into_base(
        &mut self,
        byte_len: usize,
        base: &mut [Option<Q>],
        live_base_count: &mut usize,
    ) {
        self.drain_decode_prefix(byte_len, |id, mask, deltas| {
            let i = id as usize;
            if mask == 0 {
                if base[i].take().is_some() {
                    *live_base_count -= 1;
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

    /// Marks every element ID referenced by any kept frame in `frames`.
    pub(crate) fn mark_live_ids(&self, frames: &VecDeque<Mark>, keep: &mut [bool]) {
        let mut cursor = self.cursor();
        for mark in frames {
            cursor.decode_frame(mark.byte_len as usize, |id, _, _| {
                keep[id as usize] = true;
            });
        }
    }

    /// Stream-rewrites the ring frame-by-frame with compacted IDs (`map[id] <= id`), updating each
    /// [`Mark::byte_len`] and freeing drained `16 KiB` source chunks as it goes (peak overhead
    /// `<= 1` chunk).
    pub(crate) fn remap_ids(&mut self, frames: &mut VecDeque<Mark>, map: &[u32]) {
        let mut old = std::mem::take(self);
        let mut rebuilt = DeltaRing::new();
        for mark in frames.iter_mut() {
            let start = rebuilt.len();
            old.drain_decode_prefix(mark.byte_len as usize, |id, mask, deltas| {
                let new_id = map[id as usize];
                debug_assert_ne!(new_id, u32::MAX);
                rebuilt.push_entry(new_id, mask, deltas);
            });
            mark.byte_len = (rebuilt.len() - start) as u32;
        }
        debug_assert!(old.is_empty());
        *self = rebuilt;
    }

    /// Returns a non-consuming sequential cursor starting at the oldest byte in the ring.
    pub(crate) fn cursor(&self) -> RingCursor<'_> {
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
pub(crate) struct RingCursor<'a> {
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
    pub(crate) fn decode_frame(&mut self, byte_len: usize, mut on_entry: impl FnMut(u32, u32, &Q)) {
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
pub(crate) fn decode_words(words: &[u32], mut each: impl FnMut(u32, u32, &Q)) {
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
