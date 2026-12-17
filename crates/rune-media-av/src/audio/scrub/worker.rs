//! Lock-free cursor publication, prefetch window planning, and background fetch worker for
//! [`PcmWindowStreamer`](super::PcmWindowStreamer).

use super::ScrubError;
use super::streamer::{StreamerCore, StreamerState};
use crate::lock::lock;
use std::ops::Range;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

/// Bit flag packing the scrub direction into the high bit of the atomic cursor `u64`.
const CURSOR_REVERSE_BIT: u64 = 1u64 << 63;
/// Frame-index mask for the packed atomic cursor `u64`.
pub(super) const CURSOR_FRAME_MASK: u64 = CURSOR_REVERSE_BIT - 1;
/// Bounded wait interval when the prefetch worker is idle or paused after a source error so a
/// real-time `set_cursor` update that missed opportunistic `try_lock` can never stall the worker
/// indefinitely.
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
pub(super) struct CursorAtomics {
    packed: AtomicU64,
    generation: AtomicU64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) wake_pending: AtomicBool,
}

impl CursorAtomics {
    pub(super) fn new() -> Self {
        Self {
            packed: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            #[cfg(not(target_arch = "wasm32"))]
            wake_pending: AtomicBool::new(false),
        }
    }

    pub(super) fn update(&self, frame: u64, reverse: bool) -> bool {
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

    pub(super) fn sync_into(&self, st: &mut StreamerState) -> bool {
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

#[derive(Clone, Copy)]
pub(super) enum FetchPlan {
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
    pub(super) const fn generation(self) -> u64 {
        match self {
            Self::Reset { generation, .. }
            | Self::AppendBack { generation, .. }
            | Self::PrependFront { generation, .. } => generation,
        }
    }

    pub(super) const fn frame_len(self) -> usize {
        match self {
            Self::Reset { len, .. }
            | Self::AppendBack { len, .. }
            | Self::PrependFront { len, .. } => len,
        }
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

pub(super) fn compute_next_plan(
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

pub(super) fn execute_plan(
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
            let g = core
                .wake_generation
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1)
                .max(1);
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
        let g = core
            .wake_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
            .max(1);
        core.waker.tell(g);
    }
    Ok(committed)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn worker_loop(core: Arc<StreamerCore>) {
    let channels = usize::from(core.channels);
    let mut scratch = vec![0.0f32; core.chunk_frames * channels].into_boxed_slice();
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
                let (guard, _) = core
                    .condvar
                    .wait_timeout(st, WORKER_IDLE_GRACE)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st = guard;
            }
        };

        let plan_gen = plan.generation();
        if execute_plan(&core, plan, &mut scratch).is_err() {
            // Wait for cursor change or stop before retrying after a source error.
            let mut st = lock(&core.state);
            loop {
                core.cursor.sync_into(&mut st);
                if st.stop || core.stopped.load(Ordering::Acquire) {
                    return;
                }
                if st.generation != plan_gen
                    || st.generation != core.cursor.generation.load(Ordering::Acquire)
                    || core.cursor.wake_pending.load(Ordering::SeqCst)
                {
                    break;
                }
                let (guard, _) = core
                    .condvar
                    .wait_timeout(st, WORKER_IDLE_GRACE)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st = guard;
            }
        }
    }
}
