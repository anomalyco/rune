//! Frame, clock, wake-deadline, viewport and window-state forwarders on `Runtime`.

use super::*;

struct OuterFrameGuard<'a, S: 'static> {
    rt: &'a mut Runtime<S>,
    owned: bool,
}

impl<S: 'static> Drop for OuterFrameGuard<'_, S> {
    #[inline]
    fn drop(&mut self) {
        if self.owned {
            end_outer_frame_outlined(self.rt.core_mut());
        }
    }
}

#[inline(never)]
fn end_outer_frame_outlined(core: &mut RuntimeCore) {
    core.end_outer_frame_scope();
}

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    #[inline(never)]
    fn run_frame_step(&mut self, step: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        let owned = self.core_mut().begin_outer_frame_scope();
        let guard = OuterFrameGuard { rt: self, owned };
        guard.rt.drain_headless_handle_updates();
        guard.rt.with_scoped_driver(|core, app| step(core, app));
        if guard.rt.hooks.shared_windows.is_some() || guard.rt.hooks.headless_lifecycle.is_some() {
            guard.rt.finish_headless_frame_cold();
        }
    }

    #[cold]
    #[inline(never)]
    fn finish_headless_frame_cold(&mut self) {
        self.drain_headless_shared_windows();
        self.run_headless_on_ready();
        self.poll_headless_quit_cleanup();
    }

    /// Advances animation time by `dt` real seconds, runs queued handlers, re-runs the view only
    /// if state changed, steps `Scene`, growth, scroll and reveals, and builds this frame's
    /// instances.
    ///
    /// Returns [`Self::animating`] (whether motion is still active after the frame), not whether a
    /// pending `poll` wake is scheduled; inspect [`Self::next_wake`] or [`Self::wake_deadline`].
    pub fn frame(&mut self, dt: f64) -> bool {
        let mut out = false;
        self.run_frame_step(&mut |core, app| out = core.frame(app, dt));
        out
    }

    /// Advances one frame identically to [`Self::frame`], returning the final resolved
    /// pre-rasterization semantic [`FrameSnapshot`](crate::FrameSnapshot) in logical view points
    /// without emitting GPU instances or rasterizing into the glyph / image atlases.
    ///
    /// GPU instance and atlas suppression is strictly scoped to this call; retained paint caches
    /// are invalidated so a subsequent [`Self::frame`] rebuilds GPU instances cleanly.
    pub fn frame_snapshot(&mut self, dt: f64) -> crate::SnapshotFrame {
        let mut out = None;
        self.run_frame_step(&mut |core, app| {
            out = Some(hooks::paint::frame_snapshot(core, app, dt));
        });
        out.expect("frame_snapshot step runs once")
    }

    /// Advances one frame without emitting GPU `Instance`s, `SnapshotFrame` commands, or
    /// rasterizing into the glyph / image atlases, returning `true` when the frame changed state,
    /// layout, or visuals, or another immediate frame is requested (active motion, pending work,
    /// or a wake already due at [`Self::clock`], i.e. `next_wake() == Some(Duration::ZERO)`).
    /// Returns `false` when resting, even if a future wake (`> Duration::ZERO`) is scheduled;
    /// inspect [`Self::next_wake`] or [`Self::wake_deadline`] for later deadlines.
    ///
    /// Runs the full frame pipeline—clock, timers, polls, input dispatch, view commits, layout,
    /// motion, scroll, hit-testing, hover, `ime_area`, `keep_on_screen`, `on_drawn_layout`,
    /// and `on_visible`—so headless and TUI hosts can step cheaply and only call
    /// [`Self::frame_snapshot`] when `step_headless` returns `true`.
    pub fn step_headless(&mut self, dt: f64) -> bool {
        let mut changed = false;
        self.run_frame_step(&mut |core, app| {
            changed = hooks::paint::step_headless(core, app, dt);
        });
        changed
            || self.core().stale()
            || self.core().has_immediate_wake_pending()
            || self.wake_deadline().is_some_and(|due| due <= self.clock())
    }

    /// Advances one frame `gap` seconds after the previous frame using the same
    /// `FrameClock` cap (`250 ms`) that real window hosts apply across stalls, hitches, or
    /// covered gaps: the logical app clock advances by the full `gap`, while animation time
    /// advances by at most `250 ms` (charging `catch_up` to running motion before commits and
    /// `dt` to all motion after).
    pub fn frame_after_gap(&mut self, gap: f64) -> bool {
        let mut out = false;
        self.run_frame_step(&mut |core, app| out = core.frame_after_gap(app, gap));
        out
    }

    #[doc(hidden)]
    pub fn frame_split(&mut self, catch_up: f64, dt: f64) -> bool {
        let mut out = false;
        self.run_frame_step(&mut |core, app| out = core.frame_split(app, catch_up, dt));
        out
    }

    #[inline(always)]
    #[doc(hidden)] pub fn hidden_timer_frame(&mut self) {
        self.with_scoped_driver(|core, app| core.hidden_timer_frame(app));
    }

    #[inline(always)]
    #[doc(hidden)] pub fn build_for_show(&mut self) -> bool {
        self.with_scoped_driver(|core, app| core.build_for_show(app))
    }

    #[inline(always)]
    #[doc(hidden)] pub fn hidden_wake(&mut self) -> bool {
        self.with_scoped_driver(|core, app| core.hidden_wake(app))
    }

    #[inline(always)]
    #[doc(hidden)] pub fn covered_wake(&mut self) -> bool {
        self.with_scoped_driver(|core, app| core.covered_wake(app))
    }

    /// Queue a native focus transition. Repeated notifications do not repeat the callback.
    #[inline(always)]
    pub fn window_focus(&mut self, focused: bool) {
        if self.with_scoped_driver(|core, app| core.window_focus(app, focused)) {
            self.sync_headless_primary_focus(focused);
        }
        self.drain_headless_shared_windows();
    }

    /// Whether the last focus notification delivered to this window reported it as focused.
    #[inline(always)]
    pub fn window_focused(&self) -> bool {
        self.core().host.window_focused == Some(true)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn keys_lost(&mut self) {
        self.with_scoped_driver(|core, app| core.keys_lost(app));
    }

    #[inline(always)]
    #[doc(hidden)] pub fn keys_queued(&self) -> bool {
        self.core().keys_queued()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn needs_commit(&self) -> bool {
        self.core().needs_commit()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn stale(&self) -> bool {
        self.core().stale()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn patch_pending(&self) -> bool {
        self.core().patch_pending()
    }

    /// Details of the active panic when this window is currently rendering its panic-recovery
    /// fallback UI (`None` while healthy or when panic recovery is disabled).
    #[inline(always)]
    pub fn panic_report(&self) -> Option<&crate::PanicReport> {
        self.core().panic_report()
    }

    /// Clears this window's panicked state so the next frame rebuilds its normal view from a
    /// fresh memo cache (same as [`Tx::recover_panic`]).
    #[inline(always)]
    pub fn recover_panic(&mut self) {
        self.core_mut().recover_panic();
    }

    /// Clears a tripped [`panic_boundary`](crate::panic_boundary) keyed `key` on this window so
    /// the next frame retries building its subtree (same as [`Tx::recover_panic_at`]).
    ///
    /// Has no effect when no boundary keyed `key` is currently latched.
    #[inline(always)]
    pub fn recover_panic_at(&mut self, key: &str) {
        self.core_mut().recover_panic_boundary(key);
    }

    /// Custom element shaders emitted for the current frame's `instances`.
    #[inline(always)]
    #[doc(hidden)] pub fn element_shaders(&self) -> &[crate::render::ElementShaderDraw] {
        self.core().element_shaders()
    }
    /// Linear-gradient alpha masks emitted for the current frame's `instances`.
    #[inline(always)]
    #[doc(hidden)] pub fn layer_masks(&self) -> &[crate::render::LayerMaskDraw] {
        self.core().layer_masks()
    }
    /// Shutter motion-blur draws emitted for the current frame's `instances`.
    #[inline(always)]
    #[doc(hidden)] pub fn layer_motion_blurs(&self) -> &[crate::render::LayerMotionBlurDraw] {
        self.core().layer_motion_blurs()
    }
    #[doc(hidden)] pub fn layer_scroll_fade_blurs(&self) -> &[crate::render::LayerScrollFadeBlurDraw] {
        self.core().layer_scroll_fade_blurs()
    }
    #[inline]
    #[doc(hidden)] pub fn layer_drop_shadows(&self) -> &[crate::render::LayerDropShadowDraw] {
        self.core().layer_drop_shadows()
    }
    #[doc(hidden)] pub fn layer_render_effects(&self) -> &[crate::render::LayerRenderEffectDraw] {
        self.core().layer_render_effects()
    }
    #[doc(hidden)] pub fn backdrop_filters(&self) -> &[crate::render::BackdropFilterDraw] {
        self.core().backdrop_filters()
    }
    #[doc(hidden)] pub fn effect_backdrops(&self) -> &[crate::render::EffectBackdropDraw] {
        self.core().effect_backdrops()
    }
    #[inline]
    #[doc(hidden)] pub fn presence_blur_cohort(&self) -> &[crate::render::BlurCohortSlot] {
        self.core().presence_blur_cohort()
    }

    /// Snapshot of per-window [`RetainedRegion`](crate::RetainedRegion) splice, fallback, and
    /// live-subscription counters.
    #[inline(always)]
    pub fn retained_stats(&self) -> crate::memo::retained::RetainedStats {
        self.core().commit.retained.snapshot_stats()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn last_retained_splice_order(&self) -> &[u64] {
        &self.core().commit.retained.last_splice_order
    }

    /// Opt-in debug staleness check across all mounted [`RetainedRegion`](crate::RetainedRegion)s.
    ///
    /// Re-runs each mounted region's builder under paused tracked reads without committing or
    /// incrementing `stats.commits` / `stats.rebuilds`, returning one warning per region whose
    /// freshly built subtree differs from its last committed snapshot. Snapshots are captured only
    /// when debug verification is enabled (`Runtime::verify_memos`, `set_verify_mode`, or
    /// `RUNE_VERIFY_REGION` / `RUNE_VERIFY_MEMO` / `RUNE_MEMO_AUDIT`); regions without a captured
    /// snapshot (and all regions in release builds) are skipped cleanly.
    pub fn verify_retained_regions(&mut self) -> Vec<String> {
        self.with_scoped_driver(|core, app| core.verify_retained_regions(app))
    }

    /// Marks app state changed outside a handler (the next frame re-runs the view).
    #[inline(always)]
    pub fn invalidate(&mut self) {
        self.core_mut().invalidate();
        if let Some(shared) = self.hooks.shared_windows.as_deref_mut() {
            shared.note_mutated();
        }
    }

    /// Lands every track before the next frame: growth, reveals and follow-the-end.
    #[inline(always)]
    pub fn settle_all(&mut self) {
        self.core_mut().settle_all();
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn settle_reveal(&mut self) {
        self.core_mut().settle_reveal();
    }

    #[inline(always)]
    #[doc(hidden)] pub fn ignore_minimize(&mut self, what: &str) {
        self.core_mut().ignore_minimize(what);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn take_user_close_request(&mut self) -> bool {
        self.core_mut().take_user_close_request()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn minimize_step(&mut self, event: crate::window::MinimizeEvent) -> bool {
        self.core_mut().minimize_step(event)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn schedule_pending_wakes(&mut self) {
        self.core_mut().schedule_pending_wakes();
    }

    /// Next requested wake on the unscaled app clock. None lets the shell sleep indefinitely.
    #[inline(always)]
    pub fn wake_deadline(&self) -> Option<f64> {
        let base = self.core().wake_deadline();
        match self.headless_quit_cleanup_deadline() {
            Some(d) => Some(base.map_or(d, |b| b.min(d))),
            None => base,
        }
    }

    /// The unscaled logical clock `poll` receives and handlers read via
    /// [`Tx::clock`](crate::Tx::clock), in seconds (the sum of every [`Self::frame`]'s `dt`).
    #[inline(always)]
    pub fn clock(&self) -> f64 {
        self.core().clock
    }

    /// Whether any animation, scroll momentum, reveal, or loop is still active after the last
    /// [`Self::frame`] (`Runtime::animating`).
    #[inline(always)]
    pub fn animating(&self) -> bool {
        self.core().animating
    }

    /// Names of the active sources that kept the last [`Self::frame`] returning `true` (matching
    /// trace tags such as `"tracks"`, `"scroll"`, `"virtual-fill"`, and `"text-fill"`, plus
    /// `"scroll-tell"` and `"scroll-read"` for deferred scroll follow-ups). Empty when
    /// [`Self::animating`] is `false`.
    pub fn animating_reasons(&self) -> Vec<&'static str> {
        let core = self.core();
        if !core.animating {
            return Vec::new();
        }
        let mut out = crate::runtime::types::AnimSource::names(core.anim_sources());
        if core.scroll_tell_pending() {
            out.push("scroll-tell");
        }
        if core.commit.layout_seen.pending_unprompted_scroll_read {
            out.push("scroll-read");
        }
        out
    }

    #[doc(hidden)]
    #[inline(always)]
    pub fn text_fill_only_animating(&self) -> bool {
        self.core().text_fill_only_animating()
    }

    /// Whether the last frame's commit landed every track via [`Tx::settle`](crate::Tx::settle)
    /// (`Runtime::settled`).
    #[inline(always)]
    pub fn settled(&self) -> bool {
        self.core().settled
    }

    /// Time from [`Self::clock`] until the next wake `poll` or motion asked for, rounded to
    /// nanoseconds but at least one nanosecond while a finite deadline is still ahead, and zero
    /// once it is due; `None` while nothing asked (or when the deadline is non-finite). A headless
    /// [`Self::frame`] runs `poll` at every wake inside its step, so a test can step past several
    /// at once.
    #[inline(always)]
    pub fn next_wake(&self) -> Option<std::time::Duration> {
        self.core().next_wake_duration(self.wake_deadline())
    }

    /// The native window or overlay's frame counts; `None` headless.
    #[inline(always)]
    pub fn surface_stats(&self) -> Option<crate::SurfaceStats> {
        self.core().surface_stats()
    }

    #[cfg(any(any(test, feature = "test-helpers"), feature = "frame-profile"))]
    #[inline(always)]
    #[doc(hidden)] pub fn polled_at(&self) -> f64 {
        self.core().polled_at()
    }

    #[cfg(feature = "frame-profile")]
    #[inline(always)]
    #[doc(hidden)] pub fn poll_wake_deadline(&self) -> Option<f64> {
        self.core().poll_wake_deadline()
    }

    #[cfg(feature = "frame-profile")]
    #[inline(always)]
    #[doc(hidden)] pub fn motion_wake_deadline(&self) -> Option<f64> {
        self.core().motion_wake_deadline()
    }

    #[inline(always)]
    pub fn tracing(&self) -> bool {
        self.core().tracing()
    }

    /// Attaches or replaces the scene's motion-lint trace writer.
    #[inline(always)]
    pub fn set_trace(&mut self, trace: Option<rune_motion::MotionTrace>) {
        self.core_mut().set_trace(trace);
    }

    /// Detaches and returns the scene's motion-lint trace writer, if any.
    #[inline(always)]
    pub fn take_trace(&mut self) -> Option<rune_motion::MotionTrace> {
        self.core_mut().take_trace()
    }

    /// A scalar from the actual draw path (e.g. `shell.width`).
    #[inline(always)]
    pub fn trace_channel(&mut self, name: &'static str, kind: &'static str, value: f32) {
        self.core_mut().trace_channel(name, kind, value);
    }

    /// Queues an app marker once for each attached writer. Formatting is skipped when off.
    #[inline(always)]
    pub fn trace_event(&mut self, event: impl std::fmt::Display) {
        self.core_mut().trace_event_dyn(&event);
    }

    #[cfg(feature = "frame-profile")]
    #[inline(always)]
    #[doc(hidden)] pub fn fp_loops(&self) -> Vec<String> {
        self.core().fp_loops()
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn loops_shown(&self) -> bool {
        self.core().loops_shown()
    }

    /// The window's size in its points and its scale.
    #[inline(always)]
    pub fn set_viewport(&mut self, viewport: (f32, f32), scale: f32) {
        self.core_mut().set_viewport(viewport, scale);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn step_viewport(&mut self, viewport: (f32, f32), scale: f32) {
        self.core_mut().step_viewport(viewport, scale);
    }

    /// The view's UI zoom from the last commit (`Cx::zoom`), 1 when unzoomed.
    #[inline(always)]
    pub fn zoom(&self) -> f32 {
        self.core().host.zoom()
    }

    /// A copy of the view's current [`Env`] (`system_dark` and effective view `scale`, equal to
    /// `window_scale() * zoom()`), matching [`Cx::env`](crate::Cx::env).
    ///
    /// Update `system_dark` through [`Self::set_system_dark`] and `scale` through
    /// [`Self::set_viewport`] (or [`Cx::zoom`](crate::Cx::zoom)) so dirty flags, relayout, and
    /// retained scene pixel scale stay synchronized. Because [`Env`] is `Copy`, copy it out
    /// before taking a mutable borrow of `self.state` when both are needed in the same scope.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::new(true, 2.0));
    /// assert!(rt.env().system_dark);
    /// assert_eq!(rt.env().scale, 2.0);
    /// rt.set_system_dark(false);
    /// assert!(!rt.env().system_dark);
    /// ```
    #[inline(always)]
    pub fn env(&self) -> Env {
        self.core().env()
    }

    /// The view's viewport in view points ([`Self::window_viewport`] divided by [`Self::zoom`]).
    ///
    /// Update it through [`Self::set_viewport`] so zoom, relayout, flight cancellation, layout
    /// feedback, and retained scene pixel scale stay synchronized. Because the returned tuple is
    /// `Copy`, copy it out before taking a mutable borrow of `self.state` when both are needed.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (320.0, 240.0), Env::default());
    /// assert_eq!(rt.viewport(), (320.0, 240.0));
    /// rt.set_viewport((640.0, 360.0), 2.0);
    /// assert_eq!(rt.viewport(), (640.0, 360.0));
    /// ```
    #[inline(always)]
    pub fn viewport(&self) -> (f32, f32) {
        self.core().viewport()
    }

    /// The window's size in its own points, before the view's zoom.
    #[inline(always)]
    pub fn window_viewport(&self) -> (f32, f32) {
        self.core().host.window_viewport()
    }

    /// The window's scale, before the view's zoom.
    #[inline(always)]
    pub fn window_scale(&self) -> f32 {
        self.core().host.window_scale()
    }

    /// Physical pixels per view point: what a host divides physical pointer coordinates by.
    #[inline(always)]
    pub fn input_scale(&self) -> f32 {
        self.core().input_scale()
    }

    /// A rect `[x, y, w, h]` from view points to window points.
    #[inline(always)]
    pub fn to_window(&self, r: [f32; 4]) -> [f32; 4] {
        self.core().host.to_window(r)
    }

    /// The root's natural height at the current width, in window points.
    #[inline(always)]
    pub fn content_height(&mut self) -> f32 {
        self.with_scoped_driver(|core, app| core.content_height(app))
    }

    #[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn measure_content(&mut self) -> (f32, f32) {
        self.with_scoped_driver(|core, app| core.measure_content(app))
    }

    /// The window's content top-left in global screen points (from the primary display's
    /// top-left, y down), as last reported through [`Self::set_window_origin`].
    ///
    /// Defaults to `(0.0, 0.0)`.
    #[inline(always)]
    pub fn window_origin(&self) -> (f32, f32) {
        self.core().host.window_origin()
    }

    /// Sets the window's content top-left in global screen points (from the primary display's
    /// top-left, y down) and queues [`El::on_screen_layout`](crate::El::on_screen_layout) for
    /// laid-out elements whose screen rect moved.
    ///
    /// Returns `true` when at least one `on_screen_layout` callback was queued for the next
    /// frame (so a host knows to draw a frame to deliver it). Non-finite coordinates are ignored
    /// and return `false`.
    ///
    /// Used by window and overlay hosts when a window moves, and by headless tests exercising
    /// [`El::on_screen_layout`](crate::El::on_screen_layout) (alongside
    /// [`Self::set_window_pixels`] for physical desktop-pixel coordinates).
    #[inline(always)]
    pub fn set_window_origin(&mut self, origin: (f32, f32)) -> bool {
        self.core_mut().set_window_origin(origin)
    }

    /// Zero-allocation per-window CPU/GPU resource residency snapshot across all 8 Rune owners.
    ///
    /// Native and `wasm32` web GPU hosts populate GPU owners when per-frame tracking is enabled via
    /// [`crate::render::set_residency_tracking`] or on rest/trim. On headless or CPU-only sessions
    /// without a GPU host snapshot, GPU owners report `0` bytes while `CpuGlyphAtlas` reflects
    /// live CPU glyph-atlas residency.
    #[inline]
    pub fn residency_snapshot(&self) -> crate::render::WindowResidency {
        self.core().residency_snapshot()
    }

    /// Latest per-kind GPU texture and buffer byte breakdown published by this window's renderer.
    ///
    /// Populated on demand via [`crate::Tx::read_gpu_resources`], on rest/trim, and on every drawn
    /// frame when [`crate::render::set_residency_tracking`] is enabled. Returns `None` when no GPU
    /// snapshot has been published yet (headless, CPU-only, or after GPU loss).
    #[inline]
    pub fn gpu_resource_usage(&self) -> Option<crate::render::GpuResourceUsage> {
        self.core().gpu_resource_usage()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn deliver_gpu_resource_reads_for_test(
        &mut self,
        usage: Option<crate::render::GpuResourceUsage>,
    ) -> bool {
        self.with_scoped_driver(|core, app| core.deliver_gpu_resource_reads(app, usage))
    }
}

impl crate::runtime::RuntimeCore {
    #[inline(never)]
    #[doc(hidden)] pub fn frame_after_gap(&mut self, app: &mut dyn AppDriver, gap: f64) -> bool {
        let gap = if gap.is_finite() { gap.max(0.0) } else { 0.0 };
        let step = crate::frame::clock::split(gap, self.animating);
        self.clock += (gap - step.total()).max(0.0);
        self.frame_split(app, step.catch_up, step.dt)
    }

    #[inline(never)]
    #[doc(hidden)] pub fn set_wall_time_core(&mut self, at: crate::time::SystemTime) {
        let clock = self.clock;
        self.frame.set_virtual_wall_time(at, clock);
    }

    #[inline(never)]
    #[doc(hidden)] pub fn advance_wall_time_core(&mut self, by: std::time::Duration) {
        let clock = self.clock;
        self.frame.advance_virtual_wall_time(by, clock);
    }

    #[inline(never)]
    #[doc(hidden)] pub fn wall_time_core(&self) -> crate::time::SystemTime {
        self.frame.wall_now(self.clock)
    }

    #[inline(never)]
    #[doc(hidden)] pub fn set_system_caret_blink_secs(&mut self, period: Option<(f64, f64)>) {
        let timing = period.and_then(|(on, off)| {
            crate::platform::caret_blink::CaretBlinkTiming::from_secs(on, off)
        });
        self.set_system_caret_blink(timing);
    }

    #[inline(never)]
    #[doc(hidden)] pub fn system_caret_blink_secs(&self) -> Option<(f64, f64)> {
        self.host
            .system_caret_blink()
            .map(crate::platform::caret_blink::CaretBlinkTiming::as_secs_pair)
    }

    #[inline(never)]
    #[doc(hidden)] pub fn next_wake_duration(&self, deadline: Option<f64>) -> Option<std::time::Duration> {
        let deadline = deadline?;
        if !deadline.is_finite() {
            return None;
        }
        let left = deadline - self.clock;
        if !left.is_finite() {
            return None;
        }
        if left <= 0.0 {
            return Some(std::time::Duration::ZERO);
        }
        let wait = std::time::Duration::try_from_secs_f64(left).unwrap_or(std::time::Duration::MAX);
        Some(wait.max(std::time::Duration::from_nanos(1)))
    }

    /// Nondestructive cumulative `LayoutBoundary` remount admission and seven blocker counters
    /// tagged with this runtime's internal producer identity (excluding last-commit visit fields).
    #[cfg(any(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
    #[inline]
    #[doc(hidden)] pub fn fast_path_remount_snapshot(&self) -> crate::RemountFastPathSnapshot {
        let s = &self.stats;
        crate::RemountFastPathSnapshot::new(
            self.host.companion.runtime_id(),
            s.bounded_remounts,
            crate::RemountBlockerCounts {
                multi_or_items: s.remount_blocked_multi_or_items,
                sizing_or_epoch: s.remount_blocked_sizing_or_epoch,
                scrollport: s.remount_blocked_scrollport,
                boundary_style: s.remount_blocked_boundary_style,
                interior_hazard: s.remount_blocked_interior_hazard,
                cross_boundary: s.remount_blocked_cross_boundary,
                cross_boundary_reasons: s.remount_cross_boundary_reasons,
                post_check: s.remount_blocked_post_check,
            },
        )
    }
}
