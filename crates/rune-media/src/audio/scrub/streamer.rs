//! Off-UI-thread bounded PCM window prefetch worker ([`PcmWindowStreamer`]) with `wasm32` inline
//! fallback and [`WakerSlot`] readiness notifications.

use super::{PcmWindowSource, ScrubError, StreamingPcmRing};
use crate::lock::lock;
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

struct StreamerState {
    ring: StreamingPcmRing,
    target_frame: u64,
    reverse: bool,
    generation: u64,
    last_error: Option<ScrubError>,
    stop: bool,
}

#[derive(Clone, Copy)]
enum FetchPlan {
    Reset {
        start: u64,
        len: usize,
        generation: u64,
    },
    AppendBack {
        start: u64,
        len: usize,
        generation: u64,
    },
    PrependFront {
        start: u64,
        len: usize,
        generation: u64,
    },
}

struct StreamerShared {
    source: Arc<dyn PcmWindowSource>,
    sample_rate: u32,
    channels: u16,
    total_frames: u64,
    capacity_frames: usize,
    chunk_frames: usize,
    prefetch_behind: usize,
    state: Arc<Mutex<StreamerState>>,
    waker: Arc<WakerSlot>,
    windows_loaded: Arc<AtomicU64>,
    wake_generation: Arc<AtomicU64>,
    stopped: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    condvar: Arc<Condvar>,
}

impl Drop for StreamerShared {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        {
            let mut st = lock(&self.state);
            st.stop = true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.condvar.notify_all();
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
        f.debug_struct("PcmWindowStreamer")
            .field("sample_rate", &self.shared.sample_rate)
            .field("channels", &self.shared.channels)
            .field("total_frames", &self.shared.total_frames)
            .field("capacity_frames", &self.shared.capacity_frames)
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

        let waker = Arc::new(WakerSlot::default());
        if let Some(w) = config.waker {
            waker.set(w);
        }

        let state = Arc::new(Mutex::new(StreamerState {
            ring,
            target_frame: 0,
            reverse: false,
            generation: 1,
            last_error: None,
            stop: false,
        }));
        let windows_loaded = Arc::new(AtomicU64::new(0));
        let wake_generation = Arc::new(AtomicU64::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        #[cfg(not(target_arch = "wasm32"))]
        let condvar = Arc::new(Condvar::new());

        #[cfg(not(target_arch = "wasm32"))]
        {
            let worker_source = source.clone();
            let worker_state = state.clone();
            let worker_condvar = condvar.clone();
            let worker_waker = waker.clone();
            let worker_loaded = windows_loaded.clone();
            let worker_wake_gen = wake_generation.clone();
            let worker_stopped = stopped.clone();
            let worker_ch = usize::from(channels);
            let spawn_res = std::thread::Builder::new()
                .name("rune-pcm-window".into())
                .spawn(move || {
                    worker_loop(
                        worker_source,
                        total_frames,
                        capacity_frames,
                        chunk_frames,
                        prefetch_behind,
                        worker_ch,
                        worker_state,
                        worker_condvar,
                        worker_waker,
                        worker_loaded,
                        worker_wake_gen,
                        worker_stopped,
                    );
                });
            if let Err(err) = spawn_res {
                return Err(ScrubError::Source(format!(
                    "failed to spawn PCM window streamer thread: {err}"
                )));
            }
        }

        let shared = Arc::new(StreamerShared {
            source,
            sample_rate,
            channels,
            total_frames,
            capacity_frames,
            chunk_frames,
            prefetch_behind,
            state,
            waker,
            windows_loaded,
            wake_generation,
            stopped,
            #[cfg(not(target_arch = "wasm32"))]
            condvar,
        });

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
        self.shared.sample_rate
    }

    /// Interleaved channel count per frame.
    #[must_use]
    pub fn channels(&self) -> u16 {
        self.shared.channels
    }

    /// Total frames reported by the underlying [`PcmWindowSource`].
    #[must_use]
    pub fn total_frames(&self) -> u64 {
        self.shared.total_frames
    }

    /// Bounded ring buffer capacity in frames.
    #[must_use]
    pub fn capacity_frames(&self) -> usize {
        self.shared.capacity_frames
    }

    /// Bounded ring buffer storage size in bytes.
    #[must_use]
    pub fn capacity_bytes(&self) -> usize {
        self.shared.capacity_frames * usize::from(self.shared.channels) * size_of::<f32>()
    }

    /// Cumulative count of bounded window chunks loaded from the underlying source.
    #[must_use]
    pub fn windows_loaded(&self) -> u64 {
        self.shared.windows_loaded.load(Ordering::Acquire)
    }

    /// Installs or replaces the waker notified when new PCM windows arrive.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.shared.waker.set(waker);
    }

    /// Updates the desired playhead position and scrub direction without blocking.
    pub fn set_cursor(&self, frame: u64, reverse: bool) {
        let clamped = frame.min(self.shared.total_frames);
        let changed = {
            let mut st = lock(&self.shared.state);
            if st.target_frame != clamped || st.reverse != reverse {
                st.target_frame = clamped;
                st.reverse = reverse;
                st.generation = st.generation.wrapping_add(1).max(1);
                true
            } else {
                false
            }
        };
        if changed {
            #[cfg(not(target_arch = "wasm32"))]
            self.shared.condvar.notify_all();
            #[cfg(target_arch = "wasm32")]
            drop(self.pump_once());
        }
    }

    /// Currently buffered timeline frame range `[start, end)`.
    #[must_use]
    pub fn buffered_range(&self) -> Range<u64> {
        lock(&self.shared.state).ring.buffered_range()
    }

    /// Most recent error reported by the underlying [`PcmWindowSource`], if any.
    #[must_use]
    pub fn last_error(&self) -> Option<ScrubError> {
        lock(&self.shared.state).last_error.clone()
    }

    /// Non-blocking read of contiguous frames starting at `start_frame` from the resident ring.
    pub fn read_range(&self, start_frame: u64, dst: &mut [f32]) -> usize {
        lock(&self.shared.state).ring.copy_range(start_frame, dst)
    }

    /// Non-blocking read of a single frame at `frame` into `out[..channels]`.
    pub fn read_frame(&self, frame: u64, out: &mut [f32]) -> bool {
        lock(&self.shared.state).ring.read_frame(frame, out)
    }

    /// Non-blocking interpolated read at fractional `pos` into `out[..channels]`.
    pub fn read_interpolated(&self, pos: f64, out: &mut [f32]) -> bool {
        lock(&self.shared.state).ring.read_interpolated(pos, out)
    }

    /// Synchronously fills the bounded ring around `target_frame` for deterministic headless tests
    /// or immediate scrub blip preroll.
    pub fn fill_sync(&self, target_frame: u64, reverse: bool) -> Result<Range<u64>, ScrubError> {
        self.set_cursor(target_frame, reverse);
        let max_steps = (self.shared.capacity_frames / self.shared.chunk_frames).saturating_add(4);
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
        let want_end = range.end.min(self.shared.total_frames);
        if range.start >= want_end {
            return true;
        }
        #[cfg(target_arch = "wasm32")]
        {
            drop(timeout);
            drop(self.fill_sync(range.start, false));
            let cur = self.buffered_range();
            cur.start <= range.start && cur.end >= want_end
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let deadline = rune_core::time::now().checked_add(timeout);
            let mut st = lock(&self.shared.state);
            loop {
                let cur = st.ring.buffered_range();
                if cur.start <= range.start && cur.end >= want_end {
                    return true;
                }
                if st.stop || st.last_error.is_some() {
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
                let (guard, timeout_res) = self
                    .shared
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
        let plan = {
            let st = lock(&self.shared.state);
            compute_next_plan(
                &st,
                self.shared.total_frames,
                self.shared.capacity_frames,
                self.shared.chunk_frames,
                self.shared.prefetch_behind,
            )
        };
        let Some(plan) = plan else {
            return Ok(false);
        };
        let ch = usize::from(self.shared.channels);
        let len = match plan {
            FetchPlan::Reset { len, .. }
            | FetchPlan::AppendBack { len, .. }
            | FetchPlan::PrependFront { len, .. } => len,
        };
        let mut scratch = vec![0.0f32; len * ch];
        let loaded = execute_plan(
            &self.shared.source,
            &self.shared.state,
            &self.shared.windows_loaded,
            &self.shared.wake_generation,
            &self.shared.waker,
            #[cfg(not(target_arch = "wasm32"))]
            &self.shared.condvar,
            plan,
            ch,
            &mut scratch,
        )?;
        Ok(loaded)
    }
}

impl PcmWindowSource for PcmWindowStreamer {
    fn sample_rate(&self) -> u32 {
        self.shared.sample_rate
    }

    fn channels(&self) -> u16 {
        self.shared.channels
    }

    fn total_frames(&self) -> u64 {
        self.shared.total_frames
    }

    fn read_window(&self, start_frame: u64, dst: &mut [f32]) -> Result<usize, ScrubError> {
        let ch = usize::from(self.shared.channels);
        if !dst.len().is_multiple_of(ch) {
            return Err(ScrubError::InvalidFormat(format!(
                "destination length {} is not a multiple of {ch} channels",
                dst.len()
            )));
        }
        if dst.is_empty() || start_frame >= self.shared.total_frames {
            return Ok(0);
        }
        let copied = self.read_range(start_frame, dst);
        Ok(copied)
    }
}

fn desired_window(
    target_frame: u64,
    reverse: bool,
    total_frames: u64,
    capacity_frames: usize,
    prefetch_behind: usize,
) -> Range<u64> {
    if total_frames == 0 {
        return 0..0;
    }
    let cap = (capacity_frames as u64).min(total_frames);
    let behind = (prefetch_behind as u64).min(cap.saturating_sub(1));
    if !reverse {
        let mut start = target_frame.saturating_sub(behind);
        let end = start.saturating_add(cap).min(total_frames);
        start = end.saturating_sub(cap);
        start..end
    } else {
        let mut end = target_frame.saturating_add(behind).min(total_frames);
        let start = end.saturating_sub(cap);
        end = start.saturating_add(cap).min(total_frames);
        start..end
    }
}

fn compute_next_plan(
    st: &StreamerState,
    total_frames: u64,
    capacity_frames: usize,
    chunk_frames: usize,
    prefetch_behind: usize,
) -> Option<FetchPlan> {
    if st.stop || total_frames == 0 {
        return None;
    }
    let want = desired_window(
        st.target_frame,
        st.reverse,
        total_frames,
        capacity_frames,
        prefetch_behind,
    );
    if want.start >= want.end {
        return None;
    }
    let cur = st.ring.buffered_range();
    let chunk = chunk_frames as u64;

    if st.ring.is_empty() || cur.end <= want.start || cur.start >= want.end {
        let start = if !st.reverse {
            let anchor = st.target_frame.clamp(want.start, want.end.saturating_sub(1));
            anchor
        } else {
            let anchor = st.target_frame.clamp(want.start, want.end);
            anchor.saturating_sub(chunk).max(want.start)
        };
        let len = (want.end - start).min(chunk) as usize;
        return (len > 0).then_some(FetchPlan::Reset {
            start,
            len,
            generation: st.generation,
        });
    }

    if !st.reverse {
        if cur.end < want.end {
            let len = (want.end - cur.end).min(chunk) as usize;
            return (len > 0).then_some(FetchPlan::AppendBack {
                start: cur.end,
                len,
                generation: st.generation,
            });
        }
        if cur.start > want.start {
            let start = cur.start.saturating_sub(chunk).max(want.start);
            let len = (cur.start - start) as usize;
            return (len > 0).then_some(FetchPlan::PrependFront {
                start,
                len,
                generation: st.generation,
            });
        }
    } else {
        if cur.start > want.start {
            let start = cur.start.saturating_sub(chunk).max(want.start);
            let len = (cur.start - start) as usize;
            return (len > 0).then_some(FetchPlan::PrependFront {
                start,
                len,
                generation: st.generation,
            });
        }
        if cur.end < want.end {
            let len = (want.end - cur.end).min(chunk) as usize;
            return (len > 0).then_some(FetchPlan::AppendBack {
                start: cur.end,
                len,
                generation: st.generation,
            });
        }
    }

    None
}

#[allow(clippy::too_many_arguments)]
fn execute_plan(
    source: &Arc<dyn PcmWindowSource>,
    state: &Arc<Mutex<StreamerState>>,
    windows_loaded: &AtomicU64,
    wake_generation: &AtomicU64,
    waker: &WakerSlot,
    #[cfg(not(target_arch = "wasm32"))] condvar: &Condvar,
    plan: FetchPlan,
    channels: usize,
    scratch: &mut [f32],
) -> Result<bool, ScrubError> {
    let (start, len, generation) = match plan {
        FetchPlan::Reset {
            start,
            len,
            generation,
        }
        | FetchPlan::AppendBack {
            start,
            len,
            generation,
        }
        | FetchPlan::PrependFront {
            start,
            len,
            generation,
        } => (start, len, generation),
    };
    let sample_cap = len * channels;
    let read_res = source.read_window(start, &mut scratch[..sample_cap]);
    let read_frames = match read_res {
        Ok(n) => n.min(len),
        Err(err) => {
            lock(state).last_error = Some(err.clone());
            #[cfg(not(target_arch = "wasm32"))]
            condvar.notify_all();
            let g = wake_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1).max(1);
            waker.tell(g);
            return Err(err);
        }
    };
    if read_frames == 0 {
        if len > 0 {
            let err = ScrubError::Source(format!(
                "PCM window source returned 0 frames at offset {start} (requested {len})"
            ));
            lock(state).last_error = Some(err.clone());
            #[cfg(not(target_arch = "wasm32"))]
            condvar.notify_all();
            return Err(err);
        }
        return Ok(false);
    }

    let samples = &scratch[..read_frames * channels];
    let committed = {
        let mut st = lock(state);
        if st.stop || st.generation != generation {
            false
        } else {
            st.last_error = None;
            match plan {
                FetchPlan::Reset { .. } => {
                    st.ring.clear_at(start);
                    st.ring.push_back_rolling(samples).is_ok()
                }
                FetchPlan::AppendBack { .. } => {
                    if st.ring.buffered_range().end == start {
                        st.ring.push_back_rolling(samples).is_ok()
                    } else {
                        false
                    }
                }
                FetchPlan::PrependFront { .. } => {
                    if st.ring.buffered_range().start == start.saturating_add(read_frames as u64) {
                        st.ring.push_front_rolling(samples).is_ok()
                    } else {
                        false
                    }
                }
            }
        }
    };

    if committed {
        windows_loaded.fetch_add(1, Ordering::Release);
        #[cfg(not(target_arch = "wasm32"))]
        condvar.notify_all();
        let g = wake_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1).max(1);
        waker.tell(g);
    }
    Ok(committed)
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn worker_loop(
    source: Arc<dyn PcmWindowSource>,
    total_frames: u64,
    capacity_frames: usize,
    chunk_frames: usize,
    prefetch_behind: usize,
    channels: usize,
    state: Arc<Mutex<StreamerState>>,
    condvar: Arc<Condvar>,
    waker: Arc<WakerSlot>,
    windows_loaded: Arc<AtomicU64>,
    wake_generation: Arc<AtomicU64>,
    stopped: Arc<AtomicBool>,
) {
    let mut scratch = vec![0.0f32; chunk_frames * channels].into_boxed_slice();
    loop {
        if stopped.load(Ordering::Acquire) {
            break;
        }
        let plan = {
            let mut st = lock(&state);
            loop {
                if st.stop || stopped.load(Ordering::Acquire) {
                    return;
                }
                if let Some(plan) = compute_next_plan(
                    &st,
                    total_frames,
                    capacity_frames,
                    chunk_frames,
                    prefetch_behind,
                ) {
                    break plan;
                }
                st = condvar
                    .wait(st)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        };

        let result = execute_plan(
            &source,
            &state,
            &windows_loaded,
            &wake_generation,
            &waker,
            &condvar,
            plan,
            channels,
            &mut scratch,
        );
        if result.is_err() {
            // Wait for cursor change or stop before retrying after a source error.
            let st = lock(&state);
            if st.stop || stopped.load(Ordering::Acquire) {
                return;
            }
            let _guard = condvar
                .wait(st)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}