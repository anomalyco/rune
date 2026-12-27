//! A due timer on a window that draws nothing new. `poll` runs on its own first, and the view,
//! layout and drawing wait for a frame until that poll or something else changes what shows:
//! always on a hidden window, and on a shown one while it rests.
use super::*;

#[doc(hidden)] pub mod deadlines;
#[doc(hidden)] pub mod wall;
use deadlines::KeyedWakeDeadline;
use wall::WallWakeState;

/// Maximum distinct direct unsmoothed `live_fill` nodes patched in place per quiet frame.
#[doc(hidden)] pub const MAX_DIRECT_FILL_PATCHES: usize = 32;

/// Frame loop, timer wake deadlines, action queue, pending transaction, live value latch,
/// tracing and hot-reload session state owned by [`RuntimeCore`]. Under `#[repr(C)]`, the
/// cold `pending: Tx` buffer precedes the hot per-frame fields (`wake_deadlines`, `timer_wake`,
/// `queue`, `live`) so they sit directly adjacent to [`CommitState`]'s `dirty`/`relayout` flags.
#[repr(C)]
#[doc(hidden)] pub struct FrameState {
    /// What `update` asked of the next commit.
    #[doc(hidden)] pub pending: Tx,
    #[doc(hidden)] pub idle_meter: crate::runtime::tooling_hooks::IdleMeterSlot,
    /// Hover/focus recorded by `rune::scene_hover` / `rune::scene_focus`, applied once after initial layout.
    scene_setup: Option<Box<crate::SceneSetup>>,
    /// When the frame being built will present; videos pull the picture for it.
    #[cfg(any(feature = "media", any(test, feature = "test-helpers")))]
    frame_target: Option<crate::time::Instant>,
    #[cfg(any(test, feature = "test-helpers"))]
    test_clock: Option<crate::ManualClock>,
    /// Tooling opts in before any callbacks. Absent in ordinary app runs (and on `wasm32`).
    #[cfg(not(target_arch = "wasm32"))]
    trace_channels: Option<HashMap<&'static str, (&'static str, f32)>>,
    #[cfg(feature = "hot")]
    hot: Option<crate::runtime::hot::Session>,
    /// The live-only event this frame's commit checks: its handler, and what the view had built.
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub live_check: Option<(String, live_check::ViewPrint)>,
    /// Live-only events checked (and so committed) so far.
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub live_checks: u64,
    /// Stale-view warnings printed for `Tx::live_only` handlers, each once.
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub live_only_warnings: Vec<String>,
    #[doc(hidden)] pub live_clock: Arc<()>,
    #[doc(hidden)] pub live_subscriptions: HashMap<live_latch::SourceKey, Arc<crate::live::Subscription>>,
    /// Events whose handler said `Tx::live_only`, and so didn't commit.
    #[doc(hidden)] pub live_only_skips: u64,
    /// Bumped when `latch_live` changes in-scene non-secure `LiveText` or `RangeValue` (for a11y).
    #[doc(hidden)] pub live_text_gen: u64,
    /// Bumped when `latch_live` changes `LiveText` (for `IdlePaintStamp`, excludes `RangeValue`).
    #[doc(hidden)] pub live_paint_text_gen: u64,
    /// Bumped when in-place live layout or reflow changes geometry without a commit.
    #[doc(hidden)] pub live_layout_gen: u64,
    /// True when the latest `latch_live` mutated any `LiveText` or visual `Live` property binding.
    #[doc(hidden)] pub last_latch_mutated: bool,
    /// True when every mutation in the latest `latch_live` was a direct unsmoothed `Property::Fill`.
    #[doc(hidden)] pub last_latch_only_direct_fills: bool,
    /// Distinct `(node_idx, node_id)` entries mutated by direct unsmoothed `Property::Fill` bindings.
    #[doc(hidden)] pub last_latch_direct_fills: Vec<(usize, rune_motion::NodeId)>,
    /// True during `step_motion` when `frame_step` permits the direct `live_fill` in-place patch.
    #[doc(hidden)] pub frame_direct_fill_candidate: bool,
    /// True when the latest `latch_live` touched only active unsmoothed Opacity/Offset `Tween`s.
    #[doc(hidden)] pub last_latch_only_quiet_tracks: bool,
    #[doc(hidden)] pub last_latch_quiet_tracks: Vec<(usize, rune_motion::NodeId, bool)>,
    #[doc(hidden)] pub frame_quiet_track_live_candidate: bool,
    #[doc(hidden)] pub live_size_patches: Vec<commit::live_size::LiveSizePatch>,
    #[doc(hidden)] pub live_text_reflows: Vec<commit::live_size::LiveTextReflow>,
    #[doc(hidden)] pub live_size_scratch: commit::live_size::LiveSizeScratch,
    #[doc(hidden)] pub live_size_springs: bool,
    #[doc(hidden)] pub frame_seq: u64,
    public_frame_id: u64,
    active_frame_id: u64,
    #[doc(hidden)] pub cache_counts: crate::FrameCacheCounts,
    #[doc(hidden)] pub last_damage: crate::runtime::elements::LastDamage,
    last_dt: f64,
    /// Record `events` without a trace: headless runs. Live hosts turn it off.
    record_events: bool,
    /// Debug builds check `Tx::live_only` events (`skip_view`).
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub live_only_check: bool,
    wake_deadlines: Vec<f64>,
    keyed_wakes: Vec<KeyedWakeDeadline>,
    wall_wakes: WallWakeState,
    #[cfg(any(test, feature = "test-helpers"))]
    keyed_wake_mutations: u64,
    timer_wake: TimerWake,
    /// Whether the latest `frame_step` hit `frame::drain::MAX_POLL_ROUNDS`.
    poll_capped: bool,
    /// `on_visible_rows*` follow-up commits run in the current `frame_step` (capped at `layout_read::PASSES`).
    #[doc(hidden)] pub visible_rows_followups: u8,
    /// One-shot redraw requested by `Compositor::render` (`Frame::request_redraw`); cleared at
    /// the start of the follow-up compositor render so the window returns to idle automatically.
    compositor_redraw: bool,
    /// One-shot latch set when `prepare_window_render` runs default-UI `prepare_ui` inside
    /// `FrameStage::Upload`, consumed once by `draw_default_ui` so quiet compositors skip
    /// duplicate uploads.
    default_ui_prepared: DefaultUiPrepared,
    #[doc(hidden)] pub queue: ActionQueue,
    #[doc(hidden)] pub live: live_latch::LiveLane,
}

impl FrameState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            queue: ActionQueue::default(),
            pending: Tx::default(),
            wake_deadlines: Vec::new(),
            keyed_wakes: Vec::new(),
            wall_wakes: WallWakeState::default(),
            #[cfg(any(test, feature = "test-helpers"))]
            keyed_wake_mutations: 0,
            timer_wake: Default::default(),
            poll_capped: false,
            visible_rows_followups: 0,
            compositor_redraw: false,
            default_ui_prepared: DefaultUiPrepared::None,
            frame_seq: 0,
            public_frame_id: 0,
            active_frame_id: 0,
            cache_counts: crate::FrameCacheCounts::default(),
            last_damage: crate::runtime::elements::LastDamage::default(),
            idle_meter: Default::default(),
            last_dt: 0.0,
            scene_setup: None,
            #[cfg(any(feature = "media", any(test, feature = "test-helpers")))]
            frame_target: None,
            #[cfg(any(test, feature = "test-helpers"))]
            test_clock: None,
            live: live_latch::LiveLane::new(Arc::new(|| {})),
            live_clock: Arc::new(()),
            live_subscriptions: HashMap::default(),
            live_only_skips: 0,
            live_text_gen: 0,
            live_paint_text_gen: 0,
            live_layout_gen: 0,
            last_latch_mutated: false,
            last_latch_only_direct_fills: false,
            last_latch_direct_fills: Vec::new(),
            frame_direct_fill_candidate: false,
            last_latch_only_quiet_tracks: false,
            last_latch_quiet_tracks: Vec::new(),
            frame_quiet_track_live_candidate: false,
            live_size_patches: Vec::new(),
            live_text_reflows: Vec::new(),
            live_size_scratch: commit::live_size::LiveSizeScratch::default(),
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

    /// Begins an outer frame if one is not already active, returning `true` when this call owns
    /// the outer frame scope and must call [`Self::end_outer_frame`] on exit (including panics).
    #[inline]
    #[doc(hidden)] pub fn begin_outer_frame(&mut self) -> bool {
        if self.active_frame_id != 0 {
            return false;
        }
        self.public_frame_id = self.public_frame_id.wrapping_add(1);
        if self.public_frame_id == 0 {
            self.public_frame_id = 1;
        }
        self.active_frame_id = self.public_frame_id;
        true
    }

    /// Ends the outer frame scope started by [`Self::begin_outer_frame`].
    #[inline]
    #[doc(hidden)] pub fn end_outer_frame(&mut self) {
        self.active_frame_id = 0;
    }

    /// Monotonic public frame ID while an outer frame is actively executing, or `0` outside a frame.
    #[inline]
    #[doc(hidden)] pub fn active_frame_id(&self) -> u64 {
        self.active_frame_id
    }

    /// Monotonic outer-frame ID of the current or most recently completed outer frame (`0` before
    /// the first frame). Unlike [`Self::active_frame_id`], this stays set after `end_outer_frame`
    /// so post-frame render planning (`prepare_gpu_frame`) can compare against per-frame stamps.
    #[inline]
    #[doc(hidden)] pub fn last_outer_frame_id(&self) -> u64 {
        self.public_frame_id
    }

    #[doc(hidden)] pub fn merge_scene_setup(&mut self, setup: crate::SceneSetup) {
        if setup.is_empty() { return; }
        match &mut self.scene_setup {
            Some(existing) => existing.merge(setup),
            None => self.scene_setup = Some(Box::new(setup)),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn take_scene_setup(&mut self) -> Option<crate::SceneSetup> {
        self.scene_setup.take().map(|b| *b)
    }

    #[inline]
    #[doc(hidden)] pub fn record_poll(&mut self, changed: bool) -> bool {
        self.idle_meter.polled(changed)
    }

    #[cfg(any(feature = "media", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn frame_target(&self) -> Option<crate::time::Instant> {
        self.frame_target
    }

    #[inline]
    #[doc(hidden)] pub fn set_frame_target(&mut self, at: crate::time::Instant) {
        #[cfg(any(feature = "media", any(test, feature = "test-helpers")))]
        { self.frame_target = Some(at); }
        #[cfg(not(any(feature = "media", any(test, feature = "test-helpers"))))]
        let _ = at;
    }

    #[inline]
    #[doc(hidden)] pub fn request_compositor_redraw(&mut self) {
        self.compositor_redraw = true;
    }

    #[inline]
    #[doc(hidden)] pub fn take_compositor_redraw(&mut self) -> bool {
        std::mem::take(&mut self.compositor_redraw)
    }

    #[inline]
    #[doc(hidden)] pub fn compositor_redraw_requested(&self) -> bool {
        self.compositor_redraw
    }

    /// Latches that default-UI `prepare_ui` ran inside `FrameStage::Upload` with a valid
    /// baseline (`Baseline::Shadow` or compact `Baseline::Hashes`) for `(prepare_seq, viewport,
    /// clear, fade_stops, srgb_blend, ui_paint, baseline_paint, len)`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)] pub fn latch_default_ui_prepared(
        &mut self,
        prepare_seq: u64,
        viewport: (u32, u32),
        clear: [f32; 4],
        fade_stops: [f32; 2],
        srgb_blend: bool,
        ui_paint: u64,
        baseline_paint: u64,
        len: usize,
    ) {
        self.default_ui_prepared = DefaultUiPrepared::Prepared {
            prepare_seq,
            viewport,
            clear_bits: clear.map(norm_f32_bits),
            fade_bits: fade_stops.map(norm_f32_bits),
            srgb_blend,
            ui_paint,
            baseline_paint,
            len,
        };
    }

    #[inline]
    #[doc(hidden)] pub fn clear_default_ui_prepared(&mut self) {
        self.default_ui_prepared = DefaultUiPrepared::None;
    }

    /// Consumes the one-shot pre-encode `prepare_ui` latch, verifying target (`viewport`, `clear`)
    /// and upload (`prepare_seq`, `fade_stops`, `srgb_blend`, `ui_paint`, `len`, and
    /// `baseline_matches(baseline_paint)`).
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)] pub fn take_default_ui_prepared(
        &mut self,
        prepare_seq: u64,
        viewport: (u32, u32),
        clear: [f32; 4],
        fade_stops: [f32; 2],
        srgb_blend: bool,
        ui_paint: u64,
        len: usize,
        baseline_matches: impl FnOnce(u64) -> bool,
    ) -> PreparedUiConsume {
        match std::mem::take(&mut self.default_ui_prepared) {
            DefaultUiPrepared::None => PreparedUiConsume::NotPrepared,
            DefaultUiPrepared::Prepared {
                prepare_seq: seq,
                viewport: vp,
                clear_bits,
                fade_bits,
                srgb_blend: srgb,
                ui_paint: p,
                baseline_paint,
                len: l,
            } => {
                if vp != viewport || clear_bits != clear.map(norm_f32_bits) {
                    PreparedUiConsume::TargetMismatch
                } else if seq == prepare_seq
                    && fade_bits == fade_stops.map(norm_f32_bits)
                    && srgb == srgb_blend
                    && p == ui_paint
                    && l == len
                    && baseline_matches(baseline_paint)
                {
                    PreparedUiConsume::Ready
                } else {
                    PreparedUiConsume::UploadChanged
                }
            }
        }
    }

    #[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
    #[inline]
    #[doc(hidden)] pub fn default_ui_prepared(&self) -> bool {
        self.default_ui_prepared != DefaultUiPrepared::None
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn set_test_clock(&mut self, clock: crate::ManualClock) {
        self.test_clock = Some(clock);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn test_clock_mut(&mut self) -> Option<&mut crate::ManualClock> {
        self.test_clock.as_mut()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn test_clock_now(&self) -> Option<f64> {
        self.test_clock.as_ref().map(crate::ManualClock::now)
    }

    #[inline]
    #[doc(hidden)] pub fn tracing_channels(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        return false;
        #[cfg(not(target_arch = "wasm32"))]
        self.trace_channels.is_some()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn trace_channels(&self) -> Option<&HashMap<&'static str, (&'static str, f32)>> {
        #[cfg(target_arch = "wasm32")]
        return None;
        #[cfg(not(target_arch = "wasm32"))]
        self.trace_channels.as_ref()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn enable_trace_channels(&mut self, enabled: bool) {
        #[cfg(target_arch = "wasm32")]
        let _ = enabled;
        #[cfg(not(target_arch = "wasm32"))]
        { self.trace_channels = enabled.then(Default::default); }
    }

    #[inline]
    #[doc(hidden)] pub fn record_trace_channel(&mut self, name: &'static str, kind: &'static str, value: f32) {
        #[cfg(target_arch = "wasm32")]
        let _ = (name, kind, value);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(channels) = &mut self.trace_channels {
            channels.insert(name, (kind, value));
        }
    }

    #[inline]
    #[doc(hidden)] pub fn has_hot(&self) -> bool {
        #[cfg(feature = "hot")]
        return self.hot.is_some();
        #[cfg(not(feature = "hot"))]
        false
    }

    #[cfg(feature = "hot")]
    #[inline]
    #[doc(hidden)] pub fn hot(&self) -> Option<&crate::runtime::hot::Session> {
        self.hot.as_ref()
    }

    #[cfg(all(any(test, feature = "test-helpers"), feature = "hot"))]
    #[inline]
    #[doc(hidden)] pub fn hot_mut(&mut self) -> Option<&mut crate::runtime::hot::Session> {
        self.hot.as_mut()
    }

    #[cfg(feature = "hot")]
    #[inline]
    #[doc(hidden)] pub fn set_hot(&mut self, session: crate::runtime::hot::Session) {
        self.hot = Some(session);
    }

    #[inline]
    #[doc(hidden)] pub fn hot_pending(&self) -> bool {
        #[cfg(feature = "hot")]
        return self.hot.as_ref().is_some_and(crate::runtime::hot::Session::pending);
        #[cfg(not(feature = "hot"))]
        false
    }

    #[cfg(feature = "hot")]
    #[inline]
    #[doc(hidden)] pub fn hot_changed(&mut self) -> bool {
        self.hot.as_mut().is_some_and(crate::runtime::hot::Session::changed)
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn clear_live_check(&mut self) {
        self.live_check = None;
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn take_live_check(&mut self) -> Option<(String, live_check::ViewPrint)> {
        self.live_check.take()
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn live_checks(&self) -> u64 {
        self.live_checks
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn live_only_warnings(&self) -> &[String] {
        &self.live_only_warnings
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_map(&mut self.live_subscriptions, 16);
        crate::runtime::rest::shrink_vec(&mut self.live_size_patches, 8);
        crate::runtime::rest::shrink_vec(&mut self.live_text_reflows, 8);
        crate::runtime::rest::shrink_vec(&mut self.last_latch_direct_fills, 8);
        crate::runtime::rest::shrink_vec(&mut self.last_latch_quiet_tracks, 8);
        self.live_size_scratch.rest(); self.live.text_latch.rest();
    }

    #[inline]
    #[doc(hidden)] pub fn has_live_subscriptions(&self) -> bool {
        !self.live_subscriptions.is_empty()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn live_subscription(&self, source_id: u64) -> Option<Arc<crate::live::Subscription>> {
        self.live_subscriptions.get(&live_latch::SourceKey(source_id)).cloned()
    }

    #[inline]
    #[doc(hidden)] pub fn set_last_dt(&mut self, dt: f64) {
        self.last_dt = dt;
    }

    #[inline]
    #[doc(hidden)] pub fn record_events(&self) -> bool {
        self.record_events
    }

    #[inline]
    #[doc(hidden)] pub fn set_record_events(&mut self, record: bool) {
        self.record_events = record;
    }

    #[inline]
    #[doc(hidden)] pub fn set_poll_capped(&mut self, capped: bool) {
        self.poll_capped = capped;
    }

    #[inline]
    #[doc(hidden)] pub fn poll_capped(&self) -> bool {
        self.poll_capped
    }
}

#[inline]
fn norm_f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0.0f32.to_bits()
    } else {
        v.to_bits()
    }
}

/// One-shot pre-encode `prepare_ui` latch carried on [`FrameState`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DefaultUiPrepared {
    #[default]
    None,
    /// Pre-encoded with `Baseline::Shadow` or compact `Baseline::Hashes` matching this upload;
    /// every field is re-verified before `draw_default_ui` skips `prepare_ui`.
    Prepared {
        prepare_seq: u64,
        viewport: (u32, u32),
        clear_bits: [u32; 4],
        fade_bits: [u32; 2],
        srgb_blend: bool,
        ui_paint: u64,
        baseline_paint: u64,
        len: usize,
    },
}

/// Outcome of consuming [`FrameState`]'s one-shot pre-encode `prepare_ui` latch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PreparedUiConsume {
    /// No pre-encode latch was armed for this frame.
    NotPrepared,
    /// Pre-encoded UI matches every renderer and target invariant; caller may encode `draw()`.
    Ready,
    /// Pre-encoded UI was armed, but target `viewport` or `clear` diverged; caller must disarm
    /// stale armed damage before running `prepare_ui`.
    TargetMismatch,
    /// Pre-encoded UI was invalidated by an intervening upload, renderer setting change, or
    /// runtime paint; caller must run full `prepare_ui`.
    UploadChanged,
}

/// A resting window's timer poll, and the frame it asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum TimerWake {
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

#[doc(hidden)] pub enum TimerWakeEvent {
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
    #[doc(hidden)] pub fn step(self, event: TimerWakeEvent) -> (TimerWake, Option<f64>) {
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
    #[doc(hidden)] pub fn frame_polled(&mut self, due: bool) -> bool {
        let (next, taken) = self.step(TimerWakeEvent::Frame { due });
        *self = next;
        taken.is_some()
    }

    #[doc(hidden)] pub fn polled_at(&self) -> Option<f64> {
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
    #[doc(hidden)] pub fn poll_hidden(&mut self, app: &mut dyn AppDriver) -> bool {
        let now = self.now_clock();
        if self.frame.timer_wake.asked() && self.frame.next_wake_deadline(now).is_none_or(|t| t > now) {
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
    #[doc(hidden)] pub fn poll_hidden_or_arm_follow_up(&mut self, app: &mut dyn AppDriver) -> (bool, bool) {
        let now = self.now_clock();
        if self.frame.timer_wake.asked() && self.frame.next_wake_deadline(now).is_none_or(|t| t > now) {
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
    #[doc(hidden)] pub fn poll_alone(&mut self, app: &mut dyn AppDriver) -> bool {
        self.frame.timer_wake = self.frame.timer_wake.step(TimerWakeEvent::PollAlone).0;
        if let Some(clock) = self.wall_clock() { self.clock = clock; }
        // An `update`'s `wake_after` counts from now; no frame may come to schedule it.
        self.frame.schedule_pending_wakes_from(self.clock);
        // Due timers are spent with or without a poll, as a frame spends them; one left due
        // would wake the host again every frame interval.
        let view_wall_due = self.frame.drain_due_wakes_at(self.clock);
        if view_wall_due {
            self.commit.dirty = true;
        }
        // A glyph mask cache write that came due while nothing draws (`mask_cache`).
        _ = self.text.mask_cache_frame(false);
        let patched = self.patch_pending();
        let has_poll = app.has_poll() && !self.is_panicked();
        let has_playground = app.playground().is_some_and(|p| p.polls());
        if !has_poll && !has_playground { return patched || view_wall_due; }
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
        if changed && self.drops_images_on_state_change() {
            self.drop_images();
        }
        self.frame.pending.polled_change |= changed;
        let (dirty_before, pending_picks_before) = (self.commit.dirty, self.frame.pending.cold().map_or(0, |cold| cold.pick_reads.len()));
        self.run_pick_reads(app, &mut one);
        let asks_frame = one.frame_work() || one.cold().is_some_and(|cold| cold.srgb_blend.is_some_and(|b| b != self.paint.srgb_blend()) || cold.wide_color_depth.is_some_and(|d| d != self.paint.wide_color_depth()) || cold.font_smoothing.is_some_and(|m| m != self.text.font_smoothing()) || cold.text_tuning.is_some_and(|t| t.key_bits() != self.text.text_tuning().key_bits())) || self.changes_families(&one) || (one.blur && self.kbd.focus.path().is_some());
        self.latch_after_picks(app, &mut one);
        let recheck_armed = if !changed && !self.needs_commit() && !one.frame_work() && self.frame.queue.len() == queued {
            let rechecks = one.take_cold(|cold| &mut cold.recheck_held_drag);
            self.arm_recheck_held_drags(rechecks)
        } else {
            false
        };
        let stale = changed || view_wall_due || (!dirty_before && self.commit.dirty) || self.frame.pending.cold().map_or(0, |cold| cold.pick_reads.len()) > pending_picks_before || one.frame_work() || patched || asks_frame || recheck_armed || self.frame.queue.len() > queued;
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
    #[doc(hidden)] pub fn resting_wake(&mut self, app: &mut dyn AppDriver) -> Option<bool> {
        if !self.rests() { return None; }
        let stale = self.poll_alone(app);
        let steps = self.frame.pending.has_immediate_wake_at(self.clock, self.frame.wall_now_ns(self.clock));
        // A starved fill's wake draws the frame that resumes it; the poll alone never does.
        Some(stale || self.host.window_frame.is_some() || self.host.window_opacity.is_some() || steps || self.internal_poll_wake_deadline().is_some_and(|d| d <= self.clock) || self.commit.virtual_fill.resuming(self.clock) || self.commit.virtual_items.fill_resuming(self.clock))
    }

    /// Whether the host asked for a frame after `resting_wake`. That frame doesn't poll again
    /// and its timers count from it; without one they count from the poll.
    #[doc(hidden)] pub fn resting_wake_frame(&mut self, frame: bool) {
        if frame {
            self.frame.timer_wake = self.frame.timer_wake.step(TimerWakeEvent::Asked { at: self.clock }).0;
        } else {
            self.frame.schedule_pending_wakes_from(self.clock);
        }
    }

    /// The frame a resting wake asked for won't stand for its poll: the window hid or showed,
    /// or an `AppHandle::wake` asks the next frame to poll. The poll's timers count from it.
    #[doc(hidden)] pub fn cancel_timer_frame(&mut self) {
        let (next, polled) = self.frame.timer_wake.step(TimerWakeEvent::Cancel);
        self.frame.timer_wake = next;
        let Some(polled) = polled else { return };
        self.frame.schedule_pending_wakes_from(polled);
    }

    /// Whether user input is queued in the action queue (`ActionQueue::has_input`), as
    /// distinguished from layout and state observers. Hosts check this before resting and
    /// hidden wakes check it after a poll or frame so queued input never waits for a later timer.
    #[doc(hidden)] pub fn has_input_waiting(&self) -> bool {
        self.frame.queue.has_input()
    }

    /// Nothing but a timer asks this runtime for a frame.
    #[doc(hidden)] pub fn rests(&self) -> bool {
        self.motion.loop_wake().is_none() && self.rests_except_loop()
    }

    /// `rests`, apart from a loop's own wake (`paint_cycle_tick`).
    #[doc(hidden)] pub fn rests_except_loop(&self) -> bool {
        !self.animating && self.rests_but_motion()
    }

    /// Nothing waits for a frame but motion: no commit, input, held work, live value or timer
    /// due now (`loop_step` asks the motion apart).
    #[doc(hidden)] pub fn rests_but_motion(&self) -> bool {
        self.waiting_work().is_none()
    }

    /// What waits for a frame besides motion, if anything (`rests_but_motion`).
    #[doc(hidden)] pub fn waiting_work(&self) -> Option<&'static str> {
        #[cfg(feature = "hot")]
        if self.frame.has_hot() { return Some("live edit"); }
        if self.stale() { Some("a commit or input") }
        else if self.commit.is_settling() || self.host.window_frame.is_some() || self.host.window_opacity.is_some() || (self.time_scale.is_finite() && self.time_scale > 0.0 && self.host.keyboard_inset_animating()) { Some("a settle or window frame") }
        else if self.pointer.hover_delays.waiting() || self.tooltip_waiting() || self.press_repeat_waiting() || self.internal_poll_wake_deadline().is_some_and(|d| d <= self.now_clock()) || self.drag_ends_pending() || self.pointer.drag_out_request.is_some() { Some("pointer work") }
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
        self.frame.next_wake_deadline(self.clock).is_some_and(|t| t <= self.clock)
    }
}
