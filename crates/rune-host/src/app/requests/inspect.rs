//! [`AppHandle::inspect`](crate::AppHandle::inspect) queue entries, zero-dt runtime flush, and
//! the [`DrainRuntime`] adapter used by native window hosts.

#[cfg(not(target_arch = "wasm32"))]
use std::num::NonZeroU64;

use crate::app::Update;
#[cfg(not(target_arch = "wasm32"))]
use crate::el::Tx;
use crate::runtime::{Runtime, RuntimeCore};

/// Closure queued by [`AppHandle::inspect`](crate::AppHandle::inspect).
#[doc(hidden)]
pub type Inspect<S> = Box<dyn FnOnce(&mut Runtime<S>) + Send>;

/// One FIFO entry in [`Shared`](super::Shared)'s typed update queue, keeping
/// [`AppHandle::update`](crate::AppHandle::update) and
/// [`AppHandle::inspect`](crate::AppHandle::inspect) strictly ordered relative to each other.
#[doc(hidden)]
pub enum QueuedUpdate<S: 'static> {
    Update(Update<S>),
    Inspect(Inspect<S>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct InspectStamp {
    commits: u64,
    commit_gen: u64,
    build_gen: u64,
    animating: bool,
    clock_bits: u64,
    t_bits: u64,
    live_pending: bool,
}

impl InspectStamp {
    fn of(core: &RuntimeCore) -> Self {
        Self {
            commits: core.commit.commits,
            commit_gen: core.commit.commit_gen,
            build_gen: core.tree.build_gen,
            animating: core.animating,
            clock_bits: core.clock.to_bits(),
            t_bits: core.t.to_bits(),
            live_pending: core.live_pending(),
        }
    }
}

fn needs_inspect_flush(core: &RuntimeCore) -> bool {
    core.commit.commits == 0
        || core.needs_commit()
        || core.commit.relayout
        || core.mounts_pending()
        || core.has_pending_input()
        || core.drag_ends_pending()
        || core.has_pending_hover_interaction()
}

/// Commits pending updates and drains queued input with a zero-dt frame without acquiring or
/// presenting a drawable, matching covered and immediate-input dispatch.
fn flush_runtime_for_inspect<S: 'static>(rt: &mut Runtime<S>) -> bool {
    if !needs_inspect_flush(rt.core()) {
        return false;
    }
    rt.with_scoped_driver(|core, app| {
        core.hidden_timer_frame(app);
        let wake_clock = core.polled_at();
        core.drain_hidden_input(app, wake_clock);
    });
    true
}

/// Runs one [`AppHandle::inspect`](crate::AppHandle::inspect) closure against `rt`.
///
/// Flushes any earlier uncommitted updates or queued input before `f` runs (so `f` sees the
/// current view even while the window is covered and drawing no frames), and flushes any input or
/// state changes `f` leaves behind before returning (so a following `inspect` observes the result
/// without waiting for a frame). Returns `true` when the runtime changed and a frame should be
/// drawn; a read-only call on an up-to-date runtime returns `false`.
#[inline(never)]
#[doc(hidden)]
pub fn run_inspect<S: 'static>(rt: &mut Runtime<S>, f: Inspect<S>) -> bool {
    let flushed_before = flush_runtime_for_inspect(rt);
    let stale_before = rt.core().stale();
    let before = InspectStamp::of(rt.core());
    f(rt);
    let flushed_after = flush_runtime_for_inspect(rt);
    let after = InspectStamp::of(rt.core());
    let stepped = flushed_before || flushed_after || before != after;
    if stepped {
        rt.core_mut().paint.repaint_pending = true;
    }
    stepped || (!stale_before && rt.core().stale())
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub trait DrainRuntime<S: 'static> {
    fn update_if_ordered_drain(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<NonZeroU64>);
    fn inspect_drain(&mut self, f: Inspect<S>) -> bool {
        drop(f);
        false
    }
    fn core_mut_drain(&mut self) -> &mut RuntimeCore;
}

#[cfg(not(target_arch = "wasm32"))]
impl<S: 'static> DrainRuntime<S> for Runtime<S> {
    #[inline]
    fn update_if_ordered_drain(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<NonZeroU64>) {
        self.update_if_ordered(f)
    }
    #[inline]
    fn inspect_drain(&mut self, f: Inspect<S>) -> bool {
        self.in_turn_scope(|rt| run_inspect(rt, f))
    }
    #[inline]
    fn core_mut_drain(&mut self) -> &mut RuntimeCore {
        self.core_mut()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<S: 'static> DrainRuntime<S> for crate::app::shared_runtime::HostRuntime<S> {
    #[inline]
    fn update_if_ordered_drain(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<NonZeroU64>) {
        self.update_if_ordered(f)
    }
    #[inline]
    fn inspect_drain(&mut self, f: Inspect<S>) -> bool {
        self.inspect_runtime(f)
    }
    #[inline]
    fn core_mut_drain(&mut self) -> &mut RuntimeCore {
        self.core_mut()
    }
}
