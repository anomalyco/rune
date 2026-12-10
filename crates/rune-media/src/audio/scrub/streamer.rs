//! Off-UI-thread bounded PCM window prefetch worker ([`PcmWindowStreamer`]) with `wasm32` inline
//! fallback and [`WakerSlot`] readiness notifications.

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
/// Bit flag packing the scrub direction into the high bit of the atomic cursor `u64`.
const CURSOR_REVERSE_BIT: u64 = 1u64 << 63;
/// Frame-index mask for the packed atomic cursor `u64`.
const CURSOR_FRAME_MASK: u64 = CURSOR_REVERSE_BIT - 1;
/// Short grace wait after completing work so a cursor update that missed `try_lock` right before
/// parking is still observed promptly while genuinely idle workers park indefinitely.
#[cfg(not(target_arch = "wasm32"))]
const WORKER_IDLE_GRACE: Duration = Duration::from_millis(5);

#[inline]
const fn pack_cursor(frame: u64, reverse: bool) -> u64 {
    (frame & CURSOR_FRAME_MASK) | if reverse { CURSOR_REVERSE_BIT } else { 0 }
}

#[inline]
const fn unpack_cursor(packed: u64) -> (u64, bool) {
    (packed & CURSOR_FRAME_MASK, (packed & CURSOR_REVERSE_BIT) != 0)
}

/// Lock-free cursor publication shared between audio-thread `set_cursor` and the prefetch worker.
struct CursorAtomics {
    packed: AtomicU64,
    generation: AtomicU64,
    #[cfg(not(target_arch = "wasm32"))]
    wake_pending: AtomicBool,
}

impl CursorAtomics {
    fn new() -> Self {
        Self {
            packed: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            #[cfg(not(target_arch = "wasm32"))]
            wake_pending: AtomicBool::new(false),
        }
    }

    fn update(&self, frame: u64, reverse: bool) -> bool {
        let packed = pack_cursor(frame, reverse);
        if self.packed.swap(packed, Ordering::AcqRel) != packed {
            self.generation.fetch_add(1, Ordering::Release);
            #[cfg(not(target_arch = "wasm32"))]
            self.wake_pending.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    fn sync_into(&self, st: &mut StreamerState) -> bool {
        let gen_id = self.generation.load(Ordering::Acquire);
        let (frame, reverse) = unpack_cursor(self.packed.load(Ordering::Acquire));
        let changed = st.target_frame != frame || st.reverse != reverse || st.generation != gen_id;
        if changed {
            st.target_frame = frame;
            st.reverse = reverse;
            st.generation = gen_id;
        }
        changed
    }
}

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

impl FetchPlan {
    const fn generation(self) -> u64 {
        match self {
            Self::Reset { generation, .. }
            | Self::AppendBack { generation, .. }
            | Self::PrependFront { generation, .. } => generation,
        }
    }
}

struct StreamerCore {
    source: Arc<dyn PcmWindowSource>,
    sample_rate: u32,
    channels: u16,
    total_frames: u64,
    capacity_frames: usize,
    chunk_frames: usize,
    prefetch_behind: usize,
    state: Mutex<StreamerState>,
    cursor: CursorAtomics,
    waker: WakerSlot,
    windows_loaded: AtomicU64,
    wake_generation: AtomicU64,
    stopped: AtomicBool,
    #[cfg(not(target_arch = "wasm32"))]
    condvar: Condvar,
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
            drop(timeout);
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
        let len = match plan {
            FetchPlan::Reset { len, .. }
            | FetchPlan::AppendBack { len, .. }
            | FetchPlan::PrependFront { len, .. } => len,
        };
        let mut scratch = vec![0.0f32; len * usize::from(core.channels)];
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
            st.target_frame.clamp(want.start, want.end.saturating_sub(1))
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

fn execute_plan(
    core: &StreamerCore,
    plan: FetchPlan,
    scratch: &mut [f32],
) -> Result<bool, ScrubError> {
    let channels = usize::from(core.channels);
    let generation = plan.generation();
    let (start, len) = match plan {
        FetchPlan::Reset { start, len, .. }
        | FetchPlan::AppendBack { start, len, .. }
        | FetchPlan::PrependFront { start, len, .. } => (start, len),
    };
    let sample_cap = len * channels;
    let read_frames = match core.source.read_window(start, &mut scratch[..sample_cap]) {
        Ok(n) => n.min(len),
        Err(err) => {
            lock(&core.state).last_error = Some(err.clone());
            #[cfg(not(target_arch = "wasm32"))]
            core.condvar.notify_all();
            let g = core.wake_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1).max(1);
            core.waker.tell(g);
            return Err(err);
        }
    };
    if read_frames == 0 {
        if len > 0 {
            let err = ScrubError::Source(format!(
                "PCM window source returned 0 frames at offset {start} (requested {len})"
            ));
            lock(&core.state).last_error = Some(err.clone());
            #[cfg(not(target_arch = "wasm32"))]
            core.condvar.notify_all();
            return Err(err);
        }
        return Ok(false);
    }

    let samples = &scratch[..read_frames * channels];
    let committed = {
        let mut st = lock(&core.state);
        core.cursor.sync_into(&mut st);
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
        core.windows_loaded.fetch_add(1, Ordering::Release);
        #[cfg(not(target_arch = "wasm32"))]
        core.condvar.notify_all();
        let g = core.wake_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1).max(1);
        core.waker.tell(g);
    }
    Ok(committed)
}

#[cfg(not(target_arch = "wasm32"))]
fn worker_loop(core: Arc<StreamerCore>) {
    let channels = usize::from(core.channels);
    let mut scratch = vec![0.0f32; core.chunk_frames * channels].into_boxed_slice();
    let mut had_work = false;
    loop {
        if core.stopped.load(Ordering::Acquire) {
            break;
        }
        let plan = {
            let mut st = lock(&core.state);
            loop {
                if st.stop || core.stopped.load(Ordering::Acquire) {
                    return;
                }
                core.cursor.sync_into(&mut st);
                core.cursor.wake_pending.store(false, Ordering::Release);
                if let Some(plan) = compute_next_plan(
                    &st,
                    core.total_frames,
                    core.capacity_frames,
                    core.chunk_frames,
                    core.prefetch_behind,
                ) {
                    break plan;
                }
                if st.generation != core.cursor.generation.load(Ordering::Acquire)
                    || core.cursor.wake_pending.load(Ordering::SeqCst)
                {
                    continue;
                }
                if had_work {
                    had_work = false;
                    let (guard, _) = core
                        .condvar
                        .wait_timeout(st, WORKER_IDLE_GRACE)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st = guard;
                } else {
                    st = core
                        .condvar
                        .wait(st)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
        };
        had_work = true;

        let plan_gen = plan.generation();
        if execute_plan(&core, plan, &mut scratch).is_err() {
            // Wait for cursor change or stop before retrying after a source error.
            let mut st = lock(&core.state);
            core.cursor.sync_into(&mut st);
            if st.stop || core.stopped.load(Ordering::Acquire) {
                return;
            }
            if st.generation == plan_gen && !core.cursor.wake_pending.load(Ordering::SeqCst) {
                let _guard = core
                    .condvar
                    .wait(st)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
    }
}