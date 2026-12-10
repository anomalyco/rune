//! Off-UI-thread bounded PCM window prefetch worker ([`PcmWindowStreamer`]) with `wasm32` inline
//! fallback and [`WakerSlot`] readiness notifications.

#[cfg(not(target_arch = "wasm32"))]
use super::worker::worker_loop;
use super::worker::{CURSOR_FRAME_MASK, CursorAtomics, compute_next_plan, execute_plan};
use super::{PcmWindowSource, ScrubError, StreamingPcmRing};
use crate::lock::{lock, try_lock};
use crate::video::WakerSlot;
use std::fmt;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Default bounded ring duration (~500 ms at 48 kHz).
const DEFAULT_RING_FRAMES: usize = 24_000;
/// Default streaming decode chunk (~42.7 ms at 48 kHz).
const DEFAULT_CHUNK_FRAMES: usize = 2_048;
/// Default behind-cursor warm margin (~85.3 ms at 48 kHz) so instant direction reversals stay hit.
const DEFAULT_PREFETCH_BEHIND: usize = 4_096;

/// Configuration builder for [`PcmWindowStreamer`].
#[derive(Clone)]
pub struct WindowStreamConfig {
    ring_frames: usize,
    chunk_frames: usize,
    prefetch_behind_frames: usize,
    waker: Option<rune_core::Waker>,
}

impl Default for WindowStreamConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for WindowStreamConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowStreamConfig")
            .field("ring_frames", &self.ring_frames)
            .field("chunk_frames", &self.chunk_frames)
            .field("prefetch_behind_frames", &self.prefetch_behind_frames)
            .field("waker", &self.waker.is_some())
            .finish()
    }
}

impl WindowStreamConfig {
    /// Creates default streaming configuration (24,000-frame ring, 2,048-frame chunks, 4,096-frame
    /// reverse/behind-cursor warm margin).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ring_frames: DEFAULT_RING_FRAMES,
            chunk_frames: DEFAULT_CHUNK_FRAMES,
            prefetch_behind_frames: DEFAULT_PREFETCH_BEHIND,
            waker: None,
        }
    }

    /// Sets the bounded ring buffer capacity in PCM frames.
    #[must_use]
    pub fn ring_frames(mut self, frames: usize) -> Self {
        self.ring_frames = frames;
        self
    }

    /// Sets the window chunk size decoded per background read.
    #[must_use]
    pub fn chunk_frames(mut self, frames: usize) -> Self {
        self.chunk_frames = frames;
        self
    }

    /// Sets how many frames behind the active playhead stay warmed for instant direction changes.
    #[must_use]
    pub fn prefetch_behind_frames(mut self, frames: usize) -> Self {
        self.prefetch_behind_frames = frames;
        self
    }

    /// Installs a waker notified whenever new PCM windows land in the ring.
    #[must_use]
    pub fn waker(mut self, waker: rune_core::Waker) -> Self {
        self.waker = Some(waker);
        self
    }
}

pub(super) struct StreamerState {
    pub(super) ring: StreamingPcmRing,
    pub(super) target_frame: u64,
    pub(super) reverse: bool,
    pub(super) generation: u64,
    pub(super) last_error: Option<ScrubError>,
    pub(super) stop: bool,
}

pub(super) struct StreamerCore {
    pub(super) source: Arc<dyn PcmWindowSource>,
    pub(super) sample_rate: u32,
    pub(super) channels: u16,
    pub(super) total_frames: u64,
    pub(super) capacity_frames: usize,
    pub(super) chunk_frames: usize,
    pub(super) prefetch_behind: usize,
    pub(super) state: Mutex<StreamerState>,
    pub(super) cursor: CursorAtomics,
    pub(super) waker: WakerSlot,
    pub(super) windows_loaded: AtomicU64,
    pub(super) wake_generation: AtomicU64,
    pub(super) stopped: AtomicBool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) condvar: Condvar,
}

struct StreamerShared {
    core: Arc<StreamerCore>,
}

impl Drop for StreamerShared {
    fn drop(&mut self) {
        self.core.stopped.store(true, Ordering::Release);
        {
            let mut st = lock(&self.core.state);
            st.stop = true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.core.condvar.notify_all();
    }
}

/// Cloneable, thread-safe streaming PCM window prefetcher backed by a bounded
/// [`StreamingPcmRing`].
///
/// Decodes only small bounded chunks around the active playhead on a background thread (or inline
/// on `wasm32`) so timeline scrubbing never stalls the UI thread and never buffers entire audio
/// files in memory. `Drop` is strictly non-blocking.
#[derive(Clone)]
pub struct PcmWindowStreamer {
    shared: Arc<StreamerShared>,
}

impl fmt::Debug for PcmWindowStreamer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let range = self.buffered_range();
        let core = &self.shared.core;
        f.debug_struct("PcmWindowStreamer")
            .field("sample_rate", &core.sample_rate)
            .field("channels", &core.channels)
            .field("total_frames", &core.total_frames)
            .field("capacity_frames", &core.capacity_frames)
            .field("buffered_range", &range)
            .field("windows_loaded", &self.windows_loaded())
            .finish()
    }
}

impl PcmWindowStreamer {
    /// Starts a bounded window streamer for `source`.
    pub fn new(
        source: Arc<dyn PcmWindowSource>,
        config: WindowStreamConfig,
    ) -> Result<Self, ScrubError> {
        let sample_rate = source.sample_rate();
        let channels = source.channels();
        let total_frames = source.total_frames();
        if config.chunk_frames == 0 {
            return Err(ScrubError::InvalidConfig(
                "chunk_frames must be at least 1".into(),
            ));
        }
        let ring = StreamingPcmRing::new(sample_rate, channels, config.ring_frames)?;
        let capacity_frames = ring.capacity_frames();
        let chunk_frames = config.chunk_frames.min(capacity_frames);
        let prefetch_behind = config
            .prefetch_behind_frames
            .min(capacity_frames.saturating_sub(chunk_frames));

        let waker = WakerSlot::default();
        if let Some(w) = config.waker {
            waker.set(w);
        }

        let core = Arc::new(StreamerCore {
            source,
            sample_rate,
            channels,
            total_frames,
            capacity_frames,
            chunk_frames,
            prefetch_behind,
            state: Mutex::new(StreamerState {
                ring,
                target_frame: 0,
                reverse: false,
                generation: 1,
                last_error: None,
                stop: false,
            }),
            cursor: CursorAtomics::new(),
            waker,
            windows_loaded: AtomicU64::new(0),
            wake_generation: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            #[cfg(not(target_arch = "wasm32"))]
            condvar: Condvar::new(),
        });

        #[cfg(not(target_arch = "wasm32"))]
        {
            let worker_core = core.clone();
            let spawn_res = std::thread::Builder::new()
                .name("rune-pcm-window".into())
                .spawn(move || worker_loop(worker_core));
            if let Err(err) = spawn_res {
                return Err(ScrubError::Source(format!(
                    "failed to spawn PCM window streamer thread: {err}"
                )));
            }
        }

        let shared = Arc::new(StreamerShared { core });

        let streamer = Self { shared };
        #[cfg(target_arch = "wasm32")]
        {
            drop(streamer.pump_once());
        }
        Ok(streamer)
    }

    /// Source sample rate in Hz.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.shared.core.sample_rate
    }

    /// Interleaved channel count per frame.
    #[must_use]
    pub fn channels(&self) -> u16 {
        self.shared.core.channels
    }

    /// Total frames reported by the underlying [`PcmWindowSource`].
    #[must_use]
    pub fn total_frames(&self) -> u64 {
        self.shared.core.total_frames
    }

    /// Bounded ring buffer capacity in frames.
    #[must_use]
    pub fn capacity_frames(&self) -> usize {
        self.shared.core.capacity_frames
    }

    /// Bounded ring buffer storage size in bytes.
    #[must_use]
    pub fn capacity_bytes(&self) -> usize {
        let core = &self.shared.core;
        core.capacity_frames * usize::from(core.channels) * size_of::<f32>()
    }

    /// Cumulative count of bounded window chunks loaded from the underlying source.
    #[must_use]
    pub fn windows_loaded(&self) -> u64 {
        self.shared.core.windows_loaded.load(Ordering::Acquire)
    }

    /// Installs or replaces the waker notified when new PCM windows arrive.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.shared.core.waker.set(waker);
    }

    #[inline]
    fn flush_missed_wake(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.shared.core.cursor.wake_pending.swap(false, Ordering::SeqCst) {
            self.shared.core.condvar.notify_all();
        }
    }

    /// Updates the desired playhead position and scrub direction without blocking.
    ///
    /// Safe to call from real-time audio render callbacks: publishes the new cursor atomically
    /// and performs only an opportunistic `try_lock` wake of the prefetch worker so the caller
    /// never blocks on mutex contention.
    pub fn set_cursor(&self, frame: u64, reverse: bool) {
        let core = &self.shared.core;
        let clamped = frame.min(core.total_frames).min(CURSOR_FRAME_MASK);
        if core.cursor.update(clamped, reverse) {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(mut st) = try_lock(&core.state) {
                core.cursor.sync_into(&mut st);
                core.cursor.wake_pending.store(false, Ordering::Release);
                drop(st);
                core.condvar.notify_all();
            }
            #[cfg(target_arch = "wasm32")]
            if let Some(mut st) = try_lock(&core.state) {
                core.cursor.sync_into(&mut st);
                drop(st);
                drop(self.pump_once());
            }
        }
    }

    /// Currently buffered timeline frame range `[start, end)`.
    #[must_use]
    pub fn buffered_range(&self) -> Range<u64> {
        let range = lock(&self.shared.core.state).ring.buffered_range();
        self.flush_missed_wake();
        range
    }

    /// Most recent error reported by the underlying [`PcmWindowSource`], if any.
    #[must_use]
    pub fn last_error(&self) -> Option<ScrubError> {
        let err = lock(&self.shared.core.state).last_error.clone();
        self.flush_missed_wake();
        err
    }

    /// Non-blocking `try_lock` read of contiguous frames starting at `start_frame` from the
    /// resident ring.
    ///
    /// Safe to call from real-time audio render callbacks: if the ring lock is held by the
    /// prefetch worker, fills `dst` with silence (`0.0`) and returns `0` without blocking.
    pub fn read_range(&self, start_frame: u64, dst: &mut [f32]) -> usize {
        let Some(st) = try_lock(&self.shared.core.state) else {
            dst.fill(0.0);
            return 0;
        };
        st.ring.copy_range(start_frame, dst)
    }

    /// Non-blocking `try_lock` read of a single frame at `frame` into `out[..channels]`.
    ///
    /// Safe to call from real-time audio render callbacks: if the ring lock is held by the
    /// prefetch worker, silences `out[..channels]` (up to `out.len()`) and returns `false`
    /// without blocking.
    pub fn read_frame(&self, frame: u64, out: &mut [f32]) -> bool {
        let core = &self.shared.core;
        let Some(st) = try_lock(&core.state) else {
            let n = out.len().min(usize::from(core.channels));
            out[..n].fill(0.0);
            return false;
        };
        st.ring.read_frame(frame, out)
    }

    /// Non-blocking `try_lock` interpolated read at fractional `pos` into `out[..channels]`.
    ///
    /// Safe to call from real-time audio render callbacks: if the ring lock is held by the
    /// prefetch worker, silences `out[..channels]` (up to `out.len()`) and returns `false`
    /// without blocking.
    pub fn read_interpolated(&self, pos: f64, out: &mut [f32]) -> bool {
        let core = &self.shared.core;
        let Some(st) = try_lock(&core.state) else {
            let n = out.len().min(usize::from(core.channels));
            out[..n].fill(0.0);
            return false;
        };
        st.ring.read_interpolated(pos, out)
    }

    #[cfg(test)]
    pub(super) fn hold_lock_for_test(&self) -> std::sync::MutexGuard<'_, StreamerState> {
        lock(&self.shared.core.state)
    }

    /// Synchronously fills the bounded ring around `target_frame` for deterministic headless tests
    /// or immediate scrub blip preroll.
    pub fn fill_sync(&self, target_frame: u64, reverse: bool) -> Result<Range<u64>, ScrubError> {
        let core = &self.shared.core;
        self.set_cursor(target_frame, reverse);
        let max_steps = (core.capacity_frames / core.chunk_frames).saturating_add(4);
        for _ in 0..max_steps {
            if !self.pump_once()? {
                break;
            }
        }
        Ok(self.buffered_range())
    }

    /// Waits up to `timeout` for `range` to be buffered in the ring (or fills inline on `wasm32`).
    ///
    /// Returns `true` if the full requested range (clamped to `total_frames`) is buffered.
    pub fn wait_until_buffered(&self, range: Range<u64>, timeout: Duration) -> bool {
        let core = &self.shared.core;
        let want_end = range.end.min(core.total_frames);
        if range.start >= want_end {
            return true;
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = timeout;
            drop(self.fill_sync(range.start, false));
            let cur = self.buffered_range();
            cur.start <= range.start && cur.end >= want_end
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let deadline = rune_core::time::now().checked_add(timeout);
            let mut st = lock(&core.state);
            let synced = core.cursor.sync_into(&mut st);
            if synced || core.cursor.wake_pending.swap(false, Ordering::SeqCst) {
                core.condvar.notify_all();
            }
            loop {
                let cur = st.ring.buffered_range();
                if cur.start <= range.start && cur.end >= want_end {
                    drop(st);
                    self.flush_missed_wake();
                    return true;
                }
                if st.stop || st.last_error.is_some() {
                    drop(st);
                    self.flush_missed_wake();
                    return false;
                }
                let wait_for = match deadline {
                    Some(end) => {
                        let now = rune_core::time::now();
                        if now >= end {
                            return false;
                        }
                        end.saturating_duration_since(now)
                    }
                    None => timeout.min(Duration::from_secs(60)),
                };
                let (guard, timeout_res) = core
                    .condvar
                    .wait_timeout(st, wait_for)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st = guard;
                if timeout_res.timed_out() {
                    let cur = st.ring.buffered_range();
                    return cur.start <= range.start && cur.end >= want_end;
                }
            }
        }
    }

    /// Performs at most one bounded window read synchronously. Returns `Ok(true)` if a chunk was
    /// loaded, `Ok(false)` when the target window is already warm.
    pub fn pump_once(&self) -> Result<bool, ScrubError> {
        let core = &self.shared.core;
        let plan = {
            let mut st = lock(&core.state);
            core.cursor.sync_into(&mut st);
            compute_next_plan(
                &st,
                core.total_frames,
                core.capacity_frames,
                core.chunk_frames,
                core.prefetch_behind,
            )
        };
        self.flush_missed_wake();
        let Some(plan) = plan else {
            return Ok(false);
        };
        let mut scratch = vec![0.0f32; plan.frame_len() * usize::from(core.channels)];
        execute_plan(core, plan, &mut scratch)
    }
}

impl PcmWindowSource for PcmWindowStreamer {
    fn sample_rate(&self) -> u32 {
        self.shared.core.sample_rate
    }

    fn channels(&self) -> u16 {
        self.shared.core.channels
    }

    fn total_frames(&self) -> u64 {
        self.shared.core.total_frames
    }

    fn read_window(&self, start_frame: u64, dst: &mut [f32]) -> Result<usize, ScrubError> {
        let core = &self.shared.core;
        let ch = usize::from(core.channels);
        if !dst.len().is_multiple_of(ch) {
            return Err(ScrubError::InvalidFormat(format!(
                "destination length {} is not a multiple of {ch} channels",
                dst.len()
            )));
        }
        if dst.is_empty() || start_frame >= core.total_frames {
            return Ok(0);
        }
        Ok(self.read_range(start_frame, dst))
    }
}
