//! A due timer on a window that draws nothing new. `poll` runs on its own first, and the view,
//! layout and drawing wait for a frame until that poll or something else changes what shows:
//! always on a hidden window, and on a shown one while it rests.
use super::*;

/// One armed keyed wake stored sorted by `(deadline, key)` inside [`FrameState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct KeyedWakeDeadline {
    pub(in crate::runtime) deadline: f64,
    pub(in crate::runtime) key: crate::WakeKey,
}

/// Prefix lengths of due unkeyed and keyed wakes captured before a frame's poll runs.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::runtime) struct DueWakes {
    unkeyed: usize,
    keyed: usize,
}

impl DueWakes {
    #[inline]
    pub(in crate::runtime) fn any(self) -> bool {
        self.unkeyed > 0 || self.keyed > 0
    }
}

#[inline]
fn min_deadline(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a.total_cmp(&b).is_le() { a } else { b }),
        (a, b) => a.or(b),
    }
}

#[inline]
fn insert_unkeyed_wake(deadlines: &mut Vec<f64>, deadline: f64) {
    if let Err(index) = deadlines.binary_search_by(|t| t.total_cmp(&deadline)) {
        deadlines.insert(index, deadline);
    }
}

fn apply_keyed_wake(
    keyed: &mut Vec<KeyedWakeDeadline>,
    now: f64,
    wake: crate::el::KeyedWake,
    #[cfg(test)] mutations: &mut u64,
) {
    let target = match wake.op {
        crate::el::KeyedWakeOp::At(deadline) => Some(deadline),
        crate::el::KeyedWakeOp::After(delay) => {
            crate::el::normalize_wake_deadline(now + delay.as_secs_f64(), now)
        }
        crate::el::KeyedWakeOp::Cancel => None,
    };
    let Some(deadline) = target else {
        if let Some(pos) = keyed.iter().position(|entry| entry.key == wake.key) {
            keyed.remove(pos);
            #[cfg(test)]
            { *mutations += 1; }
        }
        return;
    };
    let order = |entry: &KeyedWakeDeadline, d: f64, k: crate::WakeKey| {
        entry.deadline.total_cmp(&d).then_with(|| entry.key.cmp(&k))
    };
    if let Some(pos) = keyed.iter().position(|entry| entry.key == wake.key) {
        if keyed[pos].deadline.to_bits() == deadline.to_bits() {
            return;
        }
        #[cfg(test)]
        { *mutations += 1; }
        let after_prev = pos == 0 || order(&keyed[pos - 1], deadline, wake.key).is_lt();
        let before_next = pos + 1 == keyed.len() || order(&keyed[pos + 1], deadline, wake.key).is_gt();
        if after_prev && before_next {
            keyed[pos].deadline = deadline;
            return;
        }
        keyed.remove(pos);
    } else {
        #[cfg(test)]
        { *mutations += 1; }
    }
    let index = keyed.partition_point(|entry| order(entry, deadline, wake.key).is_lt());
    keyed.insert(index, KeyedWakeDeadline { deadline, key: wake.key });
}

/// Frame loop, timer wake deadlines, action queue, pending transaction, live value latch,
/// tracing and hot-reload session state owned by [`RuntimeCore`]. Under `#[repr(C)]`, the
/// cold `pending: Tx` buffer precedes the hot per-frame fields (`wake_deadlines`, `timer_wake`,
/// `queue`, `live`) so they sit directly adjacent to [`CommitState`]'s `dirty`/`relayout` flags.
#[repr(C)]
pub(crate) struct FrameState {
    /// What `update` asked of the next commit.
    pub(in crate::runtime) pending: Tx,
    pub(super) idle_meter: crate::tooling::perf_warn::IdleMeter,
    /// Hover/focus recorded by `rune::scene_hover` / `rune::scene_focus`, applied once after initial layout.
    scene_setup: Option<Box<crate::SceneSetup>>,
    /// When the frame being built will present; videos pull the picture for it.
    frame_target: Option<crate::time::Instant>,
    #[cfg(test)]
    test_clock: Option<crate::ManualClock>,
    /// Tooling opts in before any callbacks. Absent in ordinary app runs (and on `wasm32`).
    #[cfg(not(target_arch = "wasm32"))]
    trace_channels: Option<HashMap<&'static str, (&'static str, f32)>>,
    #[cfg(feature = "hot")]
    hot: Option<crate::hot::Session>,
    /// The live-only event this frame's commit checks: its handler, and what the view had built.
    #[cfg(debug_assertions)]
    pub(in crate::runtime) live_check: Option<(String, live_check::ViewPrint)>,
    /// Live-only events checked (and so committed) so far.
    #[cfg(debug_assertions)]
    pub(super) live_checks: u64,
    /// Stale-view warnings printed for `Tx::live_only` handlers, each once.
    #[cfg(debug_assertions)]
    pub(super) live_only_warnings: Vec<String>,
    pub(in crate::runtime) live_clock: Arc<()>,
    pub(super) live_subscriptions: HashMap<live_latch::SourceKey, Arc<crate::live::Subscription>>,
    /// Events whose handler said `Tx::live_only`, and so didn't commit.
    pub(in crate::runtime) live_only_skips: u64,
    /// Incremented once per frame when `latch_live` mutates an in-scene, non-secure `LiveText`
    /// in place without a commit, so accessibility stamps notice in O(1).
    pub(crate) live_text_gen: u64,
    pub(in crate::runtime) live_layout_gen: u64,
    /// True when the latest `latch_live` mutated any `LiveText` or `Live` property binding.
    pub(in crate::runtime) last_latch_mutated: bool,
    pub(in crate::runtime) live_size_patches: Vec<commit::live_size::LiveSizePatch>,
    pub(in crate::runtime) live_text_reflows: Vec<commit::live_size::LiveTextReflow>,
    pub(in crate::runtime) live_size_prev: Vec<(MRect, [f32; 4])>,
    pub(in crate::runtime) live_size_springs: bool,
    pub(in crate::runtime) cache_counts: crate::FrameCacheCounts,
    pub(in crate::runtime) last_damage: crate::runtime::elements::LastDamage,
    last_dt: f64,
    /// Record `events` without a trace: headless runs. Live hosts turn it off.
    record_events: bool,
    /// Debug builds check `Tx::live_only` events (`skip_view`).
    #[cfg(debug_assertions)]
    pub(super) live_only_check: bool,
    wake_deadlines: Vec<f64>,
    keyed_wakes: Vec<KeyedWakeDeadline>,
    #[cfg(test)]
    keyed_wake_mutations: u64,
    timer_wake: TimerWake,
    /// Whether the latest `frame_step` hit `frame::drain::MAX_POLL_ROUNDS`.
    poll_capped: bool,
    /// One-shot redraw requested by `Compositor::render` (`Frame::request_redraw`); cleared at
    /// the start of the follow-up compositor render so the window returns to idle automatically.
    compositor_redraw: bool,
    pub(in crate::runtime) queue: ActionQueue,
    pub(in crate::runtime) live: live_latch::LiveLane,
}

impl FrameState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    pub(in crate::runtime) fn new() -> Self {
        Self {
            queue: ActionQueue::default(),
            pending: Tx::default(),
            wake_deadlines: Vec::new(),
            keyed_wakes: Vec::new(),
            #[cfg(test)]
            keyed_wake_mutations: 0,
            timer_wake: Default::default(),
            poll_capped: false,
            compositor_redraw: false,
            cache_counts: crate::FrameCacheCounts::default(),
            last_damage: crate::runtime::elements::LastDamage::default(),
            idle_meter: Default::default(),
            last_dt: 0.0,
            scene_setup: None,
            frame_target: None,
            #[cfg(test)]
            test_clock: None,
            live: live_latch::LiveLane::new(Arc::new(|| {})),
            live_clock: Arc::new(()),
            live_subscriptions: HashMap::default(),
            live_only_skips: 0,
            live_text_gen: 0,
            live_layout_gen: 0,
            last_latch_mutated: false,
            live_size_patches: Vec::new(),
            live_text_reflows: Vec::new(),
            live_size_prev: Vec::new(),
            live_size_springs: false,
            #[cfg(debug_assertions)]
            live_only_check: true,
            #[cfg(debug_assertions)]
            live_check: None,
            #[cfg(debug_assertions)]
            live_checks: 0,
            #[cfg(debug_assertions)]
            live_only_warnings: Vec::new(),
            record_events: !cfg!(target_arch = "wasm32"),
            #[cfg(not(target_arch = "wasm32"))]
            trace_channels: None,
            #[cfg(feature = "hot")]
            hot: None,
        }
    }

    pub(crate) fn merge_scene_setup(&mut self, setup: crate::SceneSetup) {
        if setup.is_empty() { return; }
        match &mut self.scene_setup {
            Some(existing) => existing.merge(setup),
            None => self.scene_setup = Some(Box::new(setup)),
        }
    }

    #[inline]
    pub(in crate::runtime) fn take_scene_setup(&mut self) -> Option<crate::SceneSetup> {
        self.scene_setup.take().map(|b| *b)
    }

    #[inline]
    pub(in crate::runtime) fn record_poll(&mut self, changed: bool) -> bool {
        self.idle_meter.polled(changed)
    }

    #[inline]
    pub(crate) fn frame_target(&self) -> Option<crate::time::Instant> {
        self.frame_target
    }

    #[inline]
    pub(crate) fn set_frame_target(&mut self, at: crate::time::Instant) {
        self.frame_target = Some(at);
    }

    #[inline]
    pub(crate) fn request_compositor_redraw(&mut self) {
        self.compositor_redraw = true;
    }

    #[inline]
    pub(crate) fn take_compositor_redraw(&mut self) -> bool {
        std::mem::take(&mut self.compositor_redraw)
    }

    #[inline]
    pub(crate) fn compositor_redraw_requested(&self) -> bool {
        self.compositor_redraw
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn set_test_clock(&mut self, clock: crate::ManualClock) {
        self.test_clock = Some(clock);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn test_clock_mut(&mut self) -> Option<&mut crate::ManualClock> {
        self.test_clock.as_mut()
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn test_clock_now(&self) -> Option<f64> {
        self.test_clock.as_ref().map(crate::ManualClock::now)
    }

    #[inline]
    pub(crate) fn tracing_channels(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        return false;
        #[cfg(not(target_arch = "wasm32"))]
        self.trace_channels.is_some()
    }

    #[inline]
    pub(crate) fn trace_channels(&self) -> Option<&HashMap<&'static str, (&'static str, f32)>> {
        #[cfg(target_arch = "wasm32")]
        return None;
        #[cfg(not(target_arch = "wasm32"))]
        self.trace_channels.as_ref()
    }

    #[inline]
    pub(crate) fn enable_trace_channels(&mut self, enabled: bool) {
        #[cfg(target_arch = "wasm32")]
        let _ = enabled;
        #[cfg(not(target_arch = "wasm32"))]
        { self.trace_channels = enabled.then(Default::default); }
    }

    #[inline]
    pub(in crate::runtime) fn record_trace_channel(&mut self, name: &'static str, kind: &'static str, value: f32) {
        #[cfg(target_arch = "wasm32")]
        let _ = (name, kind, value);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(channels) = &mut self.trace_channels {
            channels.insert(name, (kind, value));
        }
    }

    #[inline]
    pub(crate) fn has_hot(&self) -> bool {
        #[cfg(feature = "hot")]
        return self.hot.is_some();
        #[cfg(not(feature = "hot"))]
        false
    }

    #[cfg(feature = "hot")]
    #[inline]
    pub(crate) fn hot(&self) -> Option<&crate::hot::Session> {
        self.hot.as_ref()
    }

    #[cfg(all(test, feature = "hot"))]
    #[inline]
    pub(crate) fn hot_mut(&mut self) -> Option<&mut crate::hot::Session> {
        self.hot.as_mut()
    }

    #[cfg(feature = "hot")]
    #[inline]
    pub(crate) fn set_hot(&mut self, session: crate::hot::Session) {
        self.hot = Some(session);
    }

    #[inline]
    pub(in crate::runtime) fn hot_pending(&self) -> bool {
        #[cfg(feature = "hot")]
        return self.hot.as_ref().is_some_and(crate::hot::Session::pending);
        #[cfg(not(feature = "hot"))]
        false
    }

    #[cfg(feature = "hot")]
    #[inline]
    pub(in crate::runtime) fn hot_changed(&mut self) -> bool {
        self.hot.as_mut().is_some_and(crate::hot::Session::changed)
    }

    #[cfg(debug_assertions)]
    #[inline]
    pub(in crate::runtime) fn clear_live_check(&mut self) {
        self.live_check = None;
    }

    #[cfg(debug_assertions)]
    #[inline]
    pub(in crate::runtime) fn take_live_check(&mut self) -> Option<(String, live_check::ViewPrint)> {
        self.live_check.take()
    }

    #[cfg(debug_assertions)]
    #[inline]
    pub(in crate::runtime) fn live_checks(&self) -> u64 {
        self.live_checks
    }

    #[cfg(debug_assertions)]
    #[inline]
    pub(in crate::runtime) fn live_only_warnings(&self) -> &[String] {
        &self.live_only_warnings
    }

    pub(in crate::runtime) fn rest(&mut self) {
        crate::runtime::rest::shrink_map(&mut self.live_subscriptions, 16);
        crate::runtime::rest::shrink_vec(&mut self.live_size_patches, 8);
        crate::runtime::rest::shrink_vec(&mut self.live_text_reflows, 8);
        crate::runtime::rest::shrink_clear(&mut self.live_size_prev, 64);
    }

    #[inline]
    pub(in crate::runtime) fn has_live_subscriptions(&self) -> bool {
        !self.live_subscriptions.is_empty()
    }

    #[cfg(test)]
    pub(in crate::runtime) fn live_subscription(&self, source_id: u64) -> Option<Arc<crate::live::Subscription>> {
        self.live_subscriptions.get(&live_latch::SourceKey(source_id)).cloned()
    }

    #[inline]
    pub(in crate::runtime) fn set_last_dt(&mut self, dt: f64) {
        self.last_dt = dt;
    }

    #[inline]
    pub(crate) fn record_events(&self) -> bool {
        self.record_events
    }

    #[inline]
    pub(crate) fn set_record_events(&mut self, record: bool) {
        self.record_events = record;
    }

    #[inline]
    pub(in crate::runtime) fn schedule_wakes_from(&mut self, now: f64, wakes: impl IntoIterator<Item = std::time::Duration>) {
        for delay in wakes {
            insert_unkeyed_wake(&mut self.wake_deadlines, now + delay.as_secs_f64());
        }
    }

    #[inline]
    pub(in crate::runtime) fn schedule_keyed_wakes_from(&mut self, now: f64, wakes: impl IntoIterator<Item = crate::el::KeyedWake>) {
        for wake in wakes {
            apply_keyed_wake(
                &mut self.keyed_wakes,
                now,
                wake,
                #[cfg(test)]
                &mut self.keyed_wake_mutations,
            );
        }
    }

    /// Drains and applies both unkeyed and keyed wake requests queued on `self.pending`.
    #[inline]
    pub(in crate::runtime) fn schedule_pending_wakes_from(&mut self, now: f64) {
        for delay in self.pending.wakes.drain(..) {
            insert_unkeyed_wake(&mut self.wake_deadlines, now + delay.as_secs_f64());
        }
        if let Some(cold) = self.pending.cold.as_deref_mut() {
            for wake in cold.keyed_wakes.drain(..) {
                apply_keyed_wake(
                    &mut self.keyed_wakes,
                    now,
                    wake,
                    #[cfg(test)]
                    &mut self.keyed_wake_mutations,
                );
            }
        }
    }

    #[inline]
    pub(in crate::runtime) fn next_wake_deadline(&self) -> Option<f64> {
        min_deadline(
            self.wake_deadlines.first().copied(),
            self.keyed_wakes.first().map(|entry| entry.deadline),
        )
    }

    /// Earliest armed deadline excluding any keyed wake cancelled or pushed later in
    /// `self.pending`, so coarse headless steps do not sub-step at a superseded deadline.
    #[inline]
    pub(in crate::runtime) fn next_unshadowed_wake_deadline(&self, clock: f64) -> Option<f64> {
        let pending_keyed = self.pending.cold().map_or(&[][..], |cold| cold.keyed_wakes.as_slice());
        let keyed = if pending_keyed.is_empty() {
            self.keyed_wakes.first().map(|entry| entry.deadline)
        } else {
            self.keyed_wakes
                .iter()
                .find(|entry| {
                    !pending_keyed.iter().any(|pending| {
                        pending.key == entry.key
                            && match pending.op {
                                crate::el::KeyedWakeOp::Cancel => true,
                                crate::el::KeyedWakeOp::At(due) => due > entry.deadline,
                                crate::el::KeyedWakeOp::After(delay) => {
                                    crate::el::normalize_wake_deadline(clock + delay.as_secs_f64(), clock)
                                        .is_none_or(|due| due > entry.deadline)
                                }
                            }
                    })
                })
                .map(|entry| entry.deadline)
        };
        min_deadline(self.wake_deadlines.first().copied(), keyed)
    }

    #[inline]
    pub(in crate::runtime) fn begin_frame_poll(&mut self, clock: f64) -> (bool, DueWakes) {
        if matches!(self.timer_wake, TimerWake::FollowUp { .. }) {
            let polled = self.timer_wake.frame_polled(false);
            return (polled, DueWakes::default());
        }
        let polled = self.timer_wake.frame_polled(self.next_wake_deadline().is_some_and(|t| t <= clock));
        let due = DueWakes {
            unkeyed: self.wake_deadlines.partition_point(|t| *t <= clock),
            keyed: self.keyed_wakes.partition_point(|entry| entry.deadline <= clock),
        };
        (polled, due)
    }

    #[inline]
    pub(in crate::runtime) fn set_follow_up_poll(&mut self, at: f64) {
        self.timer_wake = self.timer_wake.step(TimerWakeEvent::FollowUp { at }).0;
    }

    #[inline]
    pub(in crate::runtime) fn set_poll_capped(&mut self, capped: bool) {
        self.poll_capped = capped;
    }

    #[inline]
    pub(in crate::runtime) fn poll_capped(&self) -> bool {
        self.poll_capped
    }

    #[inline]
    pub(in crate::runtime) fn drain_due_wakes(&mut self, due: DueWakes) {
        self.wake_deadlines.drain(..due.unkeyed);
        self.keyed_wakes.drain(..due.keyed);
    }

    #[inline]
    pub(in crate::runtime) fn drain_due_wakes_at(&mut self, clock: f64) {
        let unkeyed = self.wake_deadlines.partition_point(|t| *t <= clock);
        self.wake_deadlines.drain(..unkeyed);
        let keyed = self.keyed_wakes.partition_point(|entry| entry.deadline <= clock);
        self.keyed_wakes.drain(..keyed);
    }

    #[inline]
    pub(in crate::runtime) fn polled_at(&self, fallback: f64) -> f64 {
        self.timer_wake.polled_at().unwrap_or(fallback)
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn wake_deadlines(&self) -> &[f64] {
        &self.wake_deadlines
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn keyed_wakes(&self) -> &[KeyedWakeDeadline] {
        &self.keyed_wakes
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn keyed_wakes_capacity(&self) -> usize {
        self.keyed_wakes.capacity()
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn keyed_wake_mutations(&self) -> u64 {
        self.keyed_wake_mutations
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn clear_wake_deadlines(&mut self) {
        self.wake_deadlines.clear();
        self.keyed_wakes.clear();
    }
}

/// A resting window's timer poll, and the frame it asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::runtime) enum TimerWake {
    /// No timer poll stands for a frame.
    #[default]
    Idle,
    /// A timer's poll ran `at`, and the frame it asked for is still to come. The frame takes the
    /// poll as its own, and the poll's `wake_after`s wait in `pending` to count from that frame.
    Asked { at: f64 },
    /// A frame took the poll at `polled_at` as its own.
    Taken { polled_at: f64 },
    /// Follow-up zero-dt frame draining queued input inside the same hidden or covered wake:
    /// `poll` already ran at `at` and newly scheduled timers stay armed for the next host wake.
    FollowUp { at: f64 },
}

pub(in crate::runtime) enum TimerWakeEvent {
    /// A resting wake's poll ran `at` and asked for a frame.
    Asked { at: f64 },
    /// A hidden or covered wake's follow-up frame drains queued input without re-polling.
    FollowUp { at: f64 },
    /// A frame polls; `due`: a deadline came due since the timer's poll, so it polls again.
    Frame { due: bool },
    /// The frame asked for won't stand for its poll: the window hid or showed, or a wake asks
    /// the next frame to poll.
    Cancel,
    /// A poll runs alone: no earlier poll stands for anything now.
    PollAlone,
}

impl TimerWake {
    /// The state after `event`, and, for a frame, whether a timer's poll already stands for it;
    /// for a cancel, the poll time the poll's timers count from.
    pub(in crate::runtime) fn step(self, event: TimerWakeEvent) -> (TimerWake, Option<f64>) {
        match (self, event) {
            (_, TimerWakeEvent::Asked { at }) => (TimerWake::Asked { at }, None),
            (_, TimerWakeEvent::FollowUp { at }) => (TimerWake::FollowUp { at }, None),
            (_, TimerWakeEvent::PollAlone) => (TimerWake::Idle, None),
            (TimerWake::Asked { at }, TimerWakeEvent::Frame { due: false })
            | (TimerWake::FollowUp { at }, TimerWakeEvent::Frame { .. }) => {
                (TimerWake::Taken { polled_at: at }, Some(at))
            }
            (_, TimerWakeEvent::Frame { .. }) => (TimerWake::Idle, None),
            (TimerWake::Asked { at } | TimerWake::FollowUp { at }, TimerWakeEvent::Cancel) => {
                (TimerWake::Idle, Some(at))
            }
            (state, TimerWakeEvent::Cancel) => (state, None),
        }
    }

    /// At a frame's poll: whether a timer's poll already stands for it. A deadline that came
    /// due since (`due`) still gets this frame's poll.
    pub(in crate::runtime) fn frame_polled(&mut self, due: bool) -> bool {
        let (next, taken) = self.step(TimerWakeEvent::Frame { due });
        *self = next;
        taken.is_some()
    }

    pub(in crate::runtime) fn polled_at(&self) -> Option<f64> {
        match *self {
            TimerWake::Taken { polled_at } => Some(polled_at),
            _ => None,
        }
    }

    fn asked(&self) -> bool { matches!(self, TimerWake::Asked { .. }) }
}

impl RuntimeCore {
    /// `poll` alone, for a hidden window's wake: its timers and inbox advance while nothing
    /// lays out, animates or draws. Like `update`, its changes wait, dirty, for the next frame.
    /// Returns whether the last frame went out of date: `poll` reported a change or asked for a
    /// scroll or text flight, or a live-edit patch arrived. A `wake_after` alone doesn't count.
    ///
    /// A resting wake's poll still stands for a frame it asked for that runs covered or misses
    /// its drawable: its timers count from it, and nothing polls again unless another came due.
    pub(crate) fn poll_hidden(&mut self, app: &mut dyn AppDriver) -> bool {
        let now = self.now_clock();
        if self.frame.timer_wake.asked() && self.frame.next_wake_deadline().is_none_or(|t| t > now) {
            self.cancel_timer_frame();
            return self.needs_commit();
        }
        let stale = self.poll_alone(app);
        self.frame.schedule_pending_wakes_from(self.clock);
        stale
    }

    /// Runs a hidden poll; if it leaves input or drag ends queued, arms `TimerWake::FollowUp`
    /// (preserving the poll's clock and pending wakes without re-polling) and reports
    /// `(stale, true)`. Otherwise schedules the poll's wakes and reports `(stale, false)`.
    pub(crate) fn poll_hidden_or_arm_follow_up(&mut self, app: &mut dyn AppDriver) -> (bool, bool) {
        let now = self.now_clock();
        if self.frame.timer_wake.asked() && self.frame.next_wake_deadline().is_none_or(|t| t > now) {
            self.cancel_timer_frame();
            return (self.needs_commit(), self.has_pending_input() || self.drag_ends_pending());
        }
        let stale = self.poll_alone(app);
        if self.has_pending_input() || self.drag_ends_pending() {
            let polled = self.clock;
            self.frame.set_follow_up_poll(polled);
            return (stale, true);
        }
        self.frame.schedule_pending_wakes_from(self.clock);
        (stale, false)
    }

    /// `poll_hidden`, leaving the poll's `wake_after`s in `pending`.
    pub(in crate::runtime) fn poll_alone(&mut self, app: &mut dyn AppDriver) -> bool {
        self.frame.timer_wake = self.frame.timer_wake.step(TimerWakeEvent::PollAlone).0;
        if let Some(clock) = self.wall_clock() { self.clock = clock; }
        // An `update`'s `wake_after` counts from now; no frame may come to schedule it.
        self.frame.schedule_pending_wakes_from(self.clock);
        // Due timers are spent with or without a poll, as a frame spends them; one left due
        // would wake the host again every frame interval.
        self.frame.drain_due_wakes_at(self.clock);
        // A glyph mask cache write that came due while nothing draws (`mask_cache`).
        let _ = self.text.mask_cache_frame(false);
        let patched = self.patch_pending();
        let has_poll = app.has_poll() && !self.is_panicked();
        let has_playground = app.playground().is_some_and(|p| p.polls());
        if !has_poll && !has_playground { return patched; }
        let queued = self.frame.queue.len();
        let mut one = self.transaction(app);
        let mut shared_changed = false;
        let mut changed = if has_poll {
            match self.run_poll_step(app, self.clock, &mut one, false) {
                Some(changed) => {
                    if changed && !one.stays_local() {
                        shared_changed = true;
                    }
                    changed
                }
                None => {
                    drop(one);
                    self.commit.dirty = true;
                    app.notify_state_changed();
                    return true;
                }
            }
        } else {
            false
        };
        if has_playground {
            let mut stage = self.transaction(app);
            let clock = self.clock;
            let pg = self.poll_playground(app, clock, &mut stage);
            if pg && !stage.stays_local() {
                shared_changed = true;
            }
            changed |= pg;
            merge(&mut one, stage);
        }
        self.commit.dirty |= changed;
        if shared_changed {
            app.notify_state_changed();
        }
        if changed && !self.live_visible() {
            self.drop_images();
        }
        self.frame.pending.polled_change |= changed;
        let (dirty_before, pending_picks_before) = (self.commit.dirty, self.frame.pending.cold().map_or(0, |cold| cold.pick_reads.len()));
        self.run_pick_reads(app, &mut one);
        let asks_frame = one.frame_work() || one.cold().is_some_and(|cold| cold.srgb_blend.is_some_and(|b| b != self.paint.srgb_blend()) || cold.font_smoothing.is_some_and(|m| m != self.text.smoothing)) || self.changes_families(&one) || (one.blur && self.kbd.focus.path().is_some());
        self.latch_after_picks(app, &mut one);
        let recheck_armed = if !changed && !self.needs_commit() && !one.frame_work() && self.frame.queue.len() == queued {
            let rechecks = one.take_cold(|cold| &mut cold.recheck_held_drag);
            self.arm_recheck_held_drags(rechecks)
        } else {
            false
        };
        let stale = changed || (!dirty_before && self.commit.dirty) || self.frame.pending.cold().map_or(0, |cold| cold.pick_reads.len()) > pending_picks_before || one.frame_work() || patched || asks_frame || recheck_armed || self.frame.queue.len() > queued;
        if std::mem::take(&mut one.request_poll) {
            one.wakes.push(std::time::Duration::ZERO);
        }
        merge(&mut self.frame.pending, one);
        stale
    }

    /// A shown window's due timer. While the window rests, `poll` runs alone, as on a hidden
    /// window, and the result says whether that poll wants a frame: it changed what shows,
    /// asked for a window frame, or asked for the next frame (`wake_after(ZERO)`). The host
    /// answers with `resting_wake_frame`. `None` when anything else wants this frame, which
    /// then draws as any other: motion, scrolls or a window frame in flight, queued input, a
    /// hover or tooltip delay, a loop, a live value, `SurfaceDraw` content, or a poll stepping
    /// every frame.
    pub(crate) fn resting_wake(&mut self, app: &mut dyn AppDriver) -> Option<bool> {
        if !self.rests() { return None; }
        let stale = self.poll_alone(app);
        let steps = self.frame.pending.has_immediate_wake(self.clock);
        // A starved fill's wake draws the frame that resumes it; the poll alone never does.
        Some(stale || self.host.window_frame.is_some() || self.host.window_opacity.is_some() || steps || self.commit.virtual_fill.resuming(self.clock) || self.commit.virtual_items.fill_resuming(self.clock))
    }

    /// Whether the host asked for a frame after `resting_wake`. That frame doesn't poll again
    /// and its timers count from it; without one they count from the poll.
    pub(crate) fn resting_wake_frame(&mut self, frame: bool) {
        if frame {
            self.frame.timer_wake = self.frame.timer_wake.step(TimerWakeEvent::Asked { at: self.clock }).0;
        } else {
            self.frame.schedule_pending_wakes_from(self.clock);
        }
    }

    /// The frame a resting wake asked for won't stand for its poll: the window hid or showed,
    /// or an `AppHandle::wake` asks the next frame to poll. The poll's timers count from it.
    pub(crate) fn cancel_timer_frame(&mut self) {
        let (next, polled) = self.frame.timer_wake.step(TimerWakeEvent::Cancel);
        self.frame.timer_wake = next;
        let Some(polled) = polled else { return };
        self.frame.schedule_pending_wakes_from(polled);
    }

    /// Whether user input is queued in the action queue (`ActionQueue::has_input`), as
    /// distinguished from layout and state observers. Hosts check this before resting and
    /// hidden wakes check it after a poll or frame so queued input never waits for a later timer.
    pub(crate) fn has_input_waiting(&self) -> bool {
        self.frame.queue.has_input()
    }

    /// Nothing but a timer asks this runtime for a frame.
    pub(crate) fn rests(&self) -> bool {
        self.motion.loop_wake().is_none() && self.rests_except_loop()
    }

    /// `rests`, apart from a loop's own wake (`paint_cycle_tick`).
    pub(in crate::runtime) fn rests_except_loop(&self) -> bool {
        !self.animating && self.rests_but_motion()
    }

    /// Nothing waits for a frame but motion: no commit, input, held work, live value or timer
    /// due now (`loop_step` asks the motion apart).
    pub(in crate::runtime) fn rests_but_motion(&self) -> bool {
        self.waiting_work().is_none()
    }

    /// What waits for a frame besides motion, if anything (`rests_but_motion`).
    pub(in crate::runtime) fn waiting_work(&self) -> Option<&'static str> {
        #[cfg(feature = "hot")]
        if self.frame.has_hot() { return Some("live edit"); }
        if self.stale() { Some("a commit or input") }
        else if self.commit.is_settling() || self.host.window_frame.is_some() || self.host.window_opacity.is_some() { Some("a settle or window frame") }
        else if self.pointer.hover_delays.waiting() || self.tooltip_waiting() || self.press_repeat_waiting() || self.drag_ends_pending() || self.pointer.drag_out_request.is_some() { Some("pointer work") }
        else if self.files_held() { Some("files") }
        else if self.live_pending() { Some("a live value") }
        else if self.has_pending_after_presented() { Some("an after_presented callback") }
        else if self.text.async_fallbacks_ready() { Some("async system font fallbacks") }
        else if !self.surfaces.is_empty() { Some("a native surface") }
        else if self.steps_frames() { Some("a poll that steps every frame") }
        else if self.reveal_fps() > 0.0 && self.time_scale > 0.0 && self.motion.has_fading_reveals(&self.scene) { Some("a reveal") }
        else { None }
    }

    /// The last poll asked for the next frame (`wake_after(ZERO)`, due at once): it steps
    /// something every frame.
    fn steps_frames(&self) -> bool {
        self.frame.next_wake_deadline().is_some_and(|t| t <= self.clock)
    }

    /// Whether a pending or scheduled poll wake is already due at the current clock.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_immediate_wake_pending(&self) -> bool {
        self.frame.pending.has_immediate_wake(self.clock) || self.steps_frames()
    }
}


