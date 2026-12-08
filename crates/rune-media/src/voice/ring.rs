//! Lock-free, wait-free single-producer / single-consumer (SPSC) `f32` PCM ring buffer and shared
//! stream rings for [`Voice`](super::Voice).
//!
//! Real-time CoreAudio input and render callbacks only touch atomic indices and disjoint raw slices
//! inside pre-allocated storage — zero heap allocations, zero mutex locks, and zero blocking loops.

#![allow(unsafe_code)]

use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// High bit of `read_state` held while the single consumer is actively copying out of the ring.
///
/// While set, the single producer's optional `clear()` or drop-oldest `compare_exchange` fails
/// immediately without spinning, preventing any data race on slots currently being read.
const IN_READ: u64 = 1 << 63;

/// Low 63 bits of `read_state`: monotonically non-decreasing frame index (no ABA wrap in practice;
/// at 192 kHz, 2^63 frames exceeds 1.5 million years).
const POS_MASK: u64 = !IN_READ;

/// Cache-line-padded wrapper to prevent false sharing between real-time audio and caller threads.
#[repr(align(64))]
struct CachePadded<T>(T);

/// Fixed-capacity frame-aligned SPSC ring buffer of interleaved `f32` PCM samples.
///
/// Storage is allocated once in [`SpscRing::new`] as a power-of-two number of frames and accessed
/// exclusively through disjoint subranges computed from `read_state` and `write`.
pub(super) struct SpscRing {
    ptr: NonNull<f32>,
    capacity_frames: usize,
    frame_mask: usize,
    channels: usize,
    read_state: CachePadded<AtomicU64>,
    write: CachePadded<AtomicU64>,
    clear_to: CachePadded<AtomicU64>,
    dropped_frames: CachePadded<AtomicU64>,
}

// SAFETY: `SpscRing` owns its heap allocation exclusively; concurrent access is restricted to
// strictly disjoint frame ranges synchronized via `Acquire`/`Release` atomic operations on
// `read_state`, `write`, and `clear_to`.
unsafe impl Send for SpscRing {}

// SAFETY: Same disjoint-range SPSC invariant enforced by `VoiceMic` / `VoiceSpeaker` (`&mut self`
// on single caller end) and single real-time callback end (guarded against reentrancy in `apple`).
unsafe impl Sync for SpscRing {}

impl Drop for SpscRing {
    fn drop(&mut self) {
        let total_samples = self.capacity_frames * self.channels;
        let slice_ptr = ptr::slice_from_raw_parts_mut(self.ptr.as_ptr(), total_samples);
        // SAFETY: `ptr` came from `Box::into_raw` on a boxed `[f32]` of length `total_samples` in
        // `SpscRing::new`, and `&mut self` in `Drop` guarantees no other references remain.
        unsafe { drop(Box::from_raw(slice_ptr)) };
    }
}

impl SpscRing {
    /// Allocates a ring holding at least `min_frames` (rounded up to a power of two, minimum 1)
    /// interleaved `f32` frames of `channels` samples each (minimum 1).
    pub(super) fn new(min_frames: usize, channels: u16) -> Self {
        let channels = usize::from(channels.max(1));
        let max_frames = (usize::MAX / size_of::<f32>() / channels).clamp(1, 1 << 24);
        let capacity_frames = min_frames
            .clamp(1, max_frames)
            .checked_next_power_of_two()
            .unwrap_or(max_frames.next_power_of_two() >> 1)
            .max(1);
        let total_samples = capacity_frames * channels;
        let boxed = vec![0.0_f32; total_samples].into_boxed_slice();
        let raw = Box::into_raw(boxed).cast::<f32>();
        // SAFETY: `Box::into_raw` on a non-zero-length boxed `[f32]` is always non-null.
        let ptr = unsafe { NonNull::new_unchecked(raw) };
        Self {
            ptr,
            capacity_frames,
            frame_mask: capacity_frames - 1,
            channels,
            read_state: CachePadded(AtomicU64::new(0)),
            write: CachePadded(AtomicU64::new(0)),
            clear_to: CachePadded(AtomicU64::new(0)),
            dropped_frames: CachePadded(AtomicU64::new(0)),
        }
    }

    #[inline]
    pub(super) fn capacity_frames(&self) -> usize {
        self.capacity_frames
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn channels(&self) -> usize {
        self.channels
    }

    /// Number of unread, non-cleared frames currently queued (snapshot).
    #[inline]
    pub(super) fn queued_frames(&self) -> usize {
        let w = self.write.0.load(Ordering::Acquire);
        let r = self.read_state.0.load(Ordering::Acquire) & POS_MASK;
        let c = self.clear_to.0.load(Ordering::Acquire);
        let eff_r = r.max(c).min(w);
        w.saturating_sub(eff_r) as usize
    }

    /// Number of frames currently writable without overwriting slots still visible to the consumer.
    #[inline]
    pub(super) fn free_frames(&self) -> usize {
        let w = self.write.0.load(Ordering::Relaxed);
        let r = self.read_state.0.load(Ordering::Acquire) & POS_MASK;
        let used = w.saturating_sub(r) as usize;
        self.capacity_frames.saturating_sub(used)
    }

    /// Cumulative frames dropped due to overflow on [`push_drop_oldest`](Self::push_drop_oldest).
    #[inline]
    pub(super) fn dropped_frames(&self) -> u64 {
        self.dropped_frames.0.load(Ordering::Relaxed)
    }

    /// Copies up to `free_frames()` whole interleaved frames from `src` into the ring without
    /// blocking or dropping already-queued frames. Returns the number of **frames** written.
    ///
    /// # Single-producer contract
    /// Caller must be the sole concurrent producer for this ring.
    #[inline]
    pub(super) fn push(&self, src: &[f32]) -> usize {
        let input_frames = src.len() / self.channels;
        if input_frames == 0 {
            return 0;
        }
        let w = self.write.0.load(Ordering::Relaxed);
        let r = self.read_state.0.load(Ordering::Acquire) & POS_MASK;
        let used = w.saturating_sub(r) as usize;
        let free = self.capacity_frames.saturating_sub(used);
        let to_write = input_frames.min(free);
        if to_write == 0 {
            return 0;
        }
        // SAFETY: `to_write <= free`, so frame indices `[w .. w + to_write)` modulo
        // `capacity_frames` are disjoint from `[r .. w)` currently visible to the consumer.
        unsafe { self.write_frames_at(w, src.as_ptr(), to_write) };
        self.write.0.store(w + to_write as u64, Ordering::Release);
        to_write
    }

    /// Appends whole interleaved frames from `src` without blocking, dropping the oldest queued
    /// frames if the consumer is idle (or trimming the oldest incoming overflow if the consumer is
    /// actively mid-copy). Returns `(written_frames, dropped_frames)`.
    ///
    /// # Single-producer contract
    /// Caller must be the sole concurrent producer for this ring.
    #[inline]
    pub(super) fn push_drop_oldest(&self, src: &[f32]) -> (usize, u64) {
        let total_frames = src.len() / self.channels;
        if total_frames == 0 {
            return (0, 0);
        }
        let mut dropped = 0_u64;
        let mut slice = &src[..total_frames * self.channels];
        if total_frames > self.capacity_frames {
            let skip = total_frames - self.capacity_frames;
            slice = &slice[skip * self.channels..];
            dropped += skip as u64;
        }
        let incoming = slice.len() / self.channels;
        let w = self.write.0.load(Ordering::Relaxed);
        let r_raw = self.read_state.0.load(Ordering::Acquire);
        let r = r_raw & POS_MASK;
        let used = w.saturating_sub(r) as usize;
        let mut free = self.capacity_frames.saturating_sub(used);

        if incoming > free {
            let need = incoming - free;
            if (r_raw & IN_READ) == 0 {
                let new_r = r + need as u64;
                if self
                    .read_state
                    .0
                    .compare_exchange(r_raw, new_r, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
                {
                    free = incoming;
                    dropped += need as u64;
                }
            }
            if incoming > free {
                let skip = incoming - free;
                slice = &slice[skip * self.channels..];
                dropped += skip as u64;
            }
        }

        let to_write = slice.len() / self.channels;
        if to_write > 0 {
            // SAFETY: `to_write <= free`, where `free` was synchronized against either the
            // consumer's last `Release` store or our `AcqRel` advance of `read_state` while
            // `IN_READ == 0`, so `[w .. w + to_write)` cannot alias any consumer read.
            unsafe { self.write_frames_at(w, slice.as_ptr(), to_write) };
            self.write.0.store(w + to_write as u64, Ordering::Release);
        }
        if dropped > 0 {
            self.dropped_frames.0.fetch_add(dropped, Ordering::Relaxed);
        }
        (to_write, dropped)
    }

    /// Marks all currently queued frames as discarded (for speaker barge-in) without blocking.
    ///
    /// When no consumer callback is currently inside [`pop`](Self::pop), this also advances
    /// `read_state` immediately so capacity is reclaimed at once; otherwise the consumer skips
    /// past `clear_to` on its next [`pop`](Self::pop) without counting discarded frames as played.
    ///
    /// # Single-producer contract
    /// Caller must be the sole concurrent producer for this ring.
    #[inline]
    pub(super) fn clear_producer(&self) {
        let w = self.write.0.load(Ordering::Relaxed);
        self.clear_to.0.store(w, Ordering::Release);
        let cur = self.read_state.0.load(Ordering::Acquire);
        if (cur & IN_READ) == 0 && (cur & POS_MASK) < w {
            let _advanced = self
                .read_state
                .0
                .compare_exchange(cur, w, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok();
        }
    }

    /// Discards all currently queued frames from the consumer side without blocking.
    /// Returns the number of **frames** skipped.
    ///
    /// # Single-consumer contract
    /// Caller must be the sole concurrent consumer for this ring.
    #[inline]
    pub(super) fn clear_consumer(&self) -> usize {
        let prev = self.read_state.0.fetch_or(IN_READ, Ordering::Acquire);
        let r = prev & POS_MASK;
        let w = self.write.0.load(Ordering::Acquire);
        let skipped = w.saturating_sub(r) as usize;
        self.read_state.0.store(w, Ordering::Release);
        skipped
    }

    /// Copies up to `dst.len() / channels` whole interleaved frames into `dst` without blocking.
    /// Returns the number of **frames** copied (strictly wait-free: zero loops, zero CAS retries).
    ///
    /// # Single-consumer contract
    /// Caller must be the sole concurrent consumer for this ring.
    #[inline]
    pub(super) fn pop(&self, dst: &mut [f32]) -> usize {
        let dst_frames = dst.len() / self.channels;
        let prev = self.read_state.0.fetch_or(IN_READ, Ordering::Acquire);
        let mut r = prev & POS_MASK;
        let w = self.write.0.load(Ordering::Acquire);
        let c = self.clear_to.0.load(Ordering::Acquire);
        if c > r {
            r = c.min(w);
        }
        let avail = w.saturating_sub(r) as usize;
        let to_read = avail.min(dst_frames);
        if to_read > 0 {
            // SAFETY: `IN_READ` is set in `read_state`, preventing producer `clear_producer` /
            // `push_drop_oldest` from advancing `read_state` past `r`. `w` was loaded with
            // `Acquire`, so all writes to `[r .. r + to_read)` happened-before this copy.
            unsafe { self.read_frames_at(r, dst.as_mut_ptr(), to_read) };
        }
        self.read_state.0.store(r + to_read as u64, Ordering::Release);
        to_read
    }

    /// # Safety
    /// Caller must guarantee `count_frames <= capacity_frames`, `src` is valid for reading
    /// `count_frames * self.channels` contiguous `f32` values, and `[pos .. pos + count_frames)`
    /// does not alias any concurrent consumer read.
    #[inline]
    unsafe fn write_frames_at(&self, pos: u64, src: *const f32, count_frames: usize) {
        let start = (pos as usize) & self.frame_mask;
        let first = count_frames.min(self.capacity_frames - start);
        let second = count_frames - first;
        let ch = self.channels;
        // SAFETY: `start + first <= capacity_frames` and `first * ch <= count_frames * ch`.
        unsafe {
            ptr::copy_nonoverlapping(src, self.ptr.as_ptr().add(start * ch), first * ch);
        }
        if second > 0 {
            // SAFETY: `second < capacity_frames` and `(first + second) * ch == count_frames * ch`.
            unsafe {
                ptr::copy_nonoverlapping(src.add(first * ch), self.ptr.as_ptr(), second * ch);
            }
        }
    }

    /// # Safety
    /// Caller must guarantee `count_frames <= capacity_frames`, `dst` is valid for writing
    /// `count_frames * self.channels` contiguous `f32` values, and `[pos .. pos + count_frames)`
    /// was published by the producer and cannot be overwritten until this copy completes.
    #[inline]
    unsafe fn read_frames_at(&self, pos: u64, dst: *mut f32, count_frames: usize) {
        let start = (pos as usize) & self.frame_mask;
        let first = count_frames.min(self.capacity_frames - start);
        let second = count_frames - first;
        let ch = self.channels;
        // SAFETY: `start + first <= capacity_frames` and `first * ch <= count_frames * ch`.
        unsafe {
            ptr::copy_nonoverlapping(self.ptr.as_ptr().add(start * ch), dst, first * ch);
        }
        if second > 0 {
            // SAFETY: `second < capacity_frames` and `(first + second) * ch == count_frames * ch`.
            unsafe {
                ptr::copy_nonoverlapping(self.ptr.as_ptr(), dst.add(first * ch), second * ch);
            }
        }
    }
}

/// Lock-free shared data plane owned jointly by [`Voice`](super::Voice),
/// [`VoiceMic`](super::VoiceMic), [`VoiceSpeaker`](super::VoiceSpeaker), and the audio callbacks.
pub(super) struct StreamRings {
    pub(super) mic: SpscRing,
    pub(super) speaker: SpscRing,
    pub(super) sample_rate: u32,
    pub(super) channels: u16,
    pub(super) muted: AtomicBool,
    pub(super) echo_cancellation: AtomicBool,
    pub(super) played_frames: AtomicU64,
    pub(super) closed: AtomicBool,
}

impl StreamRings {
    pub(super) fn new(
        sample_rate: u32,
        channels: u16,
        mic_frames: usize,
        speaker_frames: usize,
        muted: bool,
        echo_cancellation: bool,
    ) -> Self {
        Self {
            mic: SpscRing::new(mic_frames, channels),
            speaker: SpscRing::new(speaker_frames, channels),
            sample_rate,
            channels,
            muted: AtomicBool::new(muted),
            echo_cancellation: AtomicBool::new(echo_cancellation),
            played_frames: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        }
    }

    /// Reads interleaved speaker frames for the audio render callback (lock-free, zero-alloc).
    /// Returns the number of **frames** read. Does **not** advance `played_frames` — the caller
    /// adds `frames` once the samples are handed to the output buffer.
    #[inline]
    pub(super) fn pop_speaker(&self, dst: &mut [f32]) -> usize {
        self.speaker.pop(dst)
    }

    /// Appends microphone frames from the real-time input callback (lock-free, zero-alloc).
    /// Returns `(written_frames, dropped_frames)`.
    #[inline]
    pub(super) fn push_mic(&self, src: &[f32]) -> (usize, u64) {
        self.mic.push_drop_oldest(src)
    }
}
