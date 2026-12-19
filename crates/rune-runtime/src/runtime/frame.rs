//! Frame loop, clocks, wake deadlines, request latching and motion/paint-order stepping.
use super::*;

#[doc(hidden)] pub mod drain;
#[doc(hidden)] pub mod hidden;
#[doc(hidden)] pub mod host_bridge;
#[doc(hidden)] pub mod idle_paint;
#[doc(hidden)] pub mod latch;
#[doc(hidden)] pub mod motion;
#[doc(hidden)] pub mod mount;
#[doc(hidden)] pub mod scene_setup;
#[doc(hidden)] pub mod step;
#[doc(hidden)] pub mod wakes;

/// Side effects collected across a frame (`open_urls`, `open_paths`, `haptics`) and committed
/// once at the end of [`RuntimeCore::frame`] so they align with the presented frame.
#[derive(Default)]
#[doc(hidden)] pub struct EndOfFrameRequests {
    pub open_urls: Vec<crate::open_url::Link>,
    pub open_paths: Vec<crate::open_path::PathRequest>,
    pub open_with_paths: Vec<crate::open_path::OpenWithCall>,
    pub trash_paths: Vec<crate::open_path::TrashCall>,
    pub quick_look_paths: Vec<std::path::PathBuf>,
    pub look_ups: Vec<crate::look_up::PendingLookUp>,
    pub haptics: Vec<crate::Haptic>,
}

impl EndOfFrameRequests {
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.open_urls.is_empty()
            && self.open_paths.is_empty()
            && self.open_with_paths.is_empty()
            && self.trash_paths.is_empty()
            && self.quick_look_paths.is_empty()
            && self.look_ups.is_empty()
            && self.haptics.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn take_from(tx: &mut Tx) -> Self {
        let Some(cold) = tx.cold.as_deref_mut() else {
            return Self::default();
        };
        Self {
            open_urls: std::mem::take(&mut cold.open_urls),
            open_paths: std::mem::take(&mut cold.open_paths),
            open_with_paths: std::mem::take(&mut cold.open_with_paths),
            trash_paths: std::mem::take(&mut cold.trash_paths),
            quick_look_paths: std::mem::take(&mut cold.quick_look_paths),
            look_ups: std::mem::take(&mut cold.look_ups),
            haptics: std::mem::take(&mut cold.haptics),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn extend_from(&mut self, tx: &mut Tx) {
        let Some(cold) = tx.cold.as_deref_mut() else {
            return;
        };
        self.open_urls.extend(std::mem::take(&mut cold.open_urls));
        self.open_paths.extend(std::mem::take(&mut cold.open_paths));
        self.open_with_paths.extend(std::mem::take(&mut cold.open_with_paths));
        self.trash_paths.extend(std::mem::take(&mut cold.trash_paths));
        self.quick_look_paths.extend(std::mem::take(&mut cold.quick_look_paths));
        self.look_ups.extend(std::mem::take(&mut cold.look_ups));
        self.haptics.extend(std::mem::take(&mut cold.haptics));
    }

    #[doc(hidden)] pub fn extend(&mut self, other: Self) {
        self.open_urls.extend(other.open_urls);
        self.open_paths.extend(other.open_paths);
        self.open_with_paths.extend(other.open_with_paths);
        self.trash_paths.extend(other.trash_paths);
        self.quick_look_paths.extend(other.quick_look_paths);
        self.look_ups.extend(other.look_ups);
        self.haptics.extend(other.haptics);
    }

    #[doc(hidden)] pub fn restore_into(self, tx: &mut Tx) {
        if self.open_urls.is_empty()
            && self.open_paths.is_empty()
            && self.open_with_paths.is_empty()
            && self.trash_paths.is_empty()
            && self.quick_look_paths.is_empty()
            && self.look_ups.is_empty()
            && self.haptics.is_empty()
        {
            return;
        }
        let cold = tx.cold_mut();
        cold.open_urls.extend(self.open_urls);
        cold.open_paths.extend(self.open_paths);
        cold.open_with_paths.extend(self.open_with_paths);
        cold.trash_paths.extend(self.trash_paths);
        cold.quick_look_paths.extend(self.quick_look_paths);
        cold.look_ups.extend(self.look_ups);
        cold.haptics.extend(self.haptics);
    }
}

impl RuntimeCore {
    /// The last committed frame is out of date: state changed (an update, poll or handler), or
    /// one asked for a scroll or text flight that waits for the next frame.
    #[doc(hidden)] pub fn needs_commit(&self) -> bool {
        self.commit.dirty
            || self.scroll_tell_pending()
            || self.frame.pending.frame_work()
            || self.patch_pending()
            || self.commit.retained.has_pending_live()
    }

    /// Whether app state may differ from the last committed virtual-list snapshot.
    #[inline]
    #[doc(hidden)] pub fn prefix_hydration_state_untrusted(&self) -> bool {
        self.commit.dirty || self.commit.state_dirty || self.scroll_tell_pending()
            || self.commit.is_settling() || self.commit.retained.has_pending_live()
    }

    /// Like [`Self::needs_commit`], excluding pending pure instant vertical `scroll_offsets` so
    /// an armed `PoseOnly` scrollport can pre-verify and route in-certificate `Tx::scroll_to_y`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn needs_commit_excluding_pose_scroll(&self) -> bool {
        self.commit.dirty
            || self.scroll_tell_pending()
            || (self.frame.pending.frame_work()
                && !self.frame.pending.is_only_instant_vertical_scroll_offsets())
            || self.patch_pending()
            || self.commit.retained.has_pending_live()
    }

    /// Attempts to route pending pure instant vertical `Tx::scroll_to_y` requests in
    /// `self.frame.pending` directly into the armed `PoseOnly` `VirtualWindowCertificate` without
    /// forcing a full rebuild. Leaves `self.frame.pending` untouched and returns `false`
    /// (fail-closed) whenever any mutation, stale extent, or out-of-certificate offset is present.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn try_route_pending_pose_scroll(&mut self, app: &mut dyn AppDriver) -> bool {
        if self.needs_commit_excluding_pose_scroll()
            || self.commit.relayout
            || self.paint.repaint_pending
            || self.has_pending_input()
            || self.live_pending()
            || !self.frame.pending.is_only_instant_vertical_scroll_offsets()
        {
            return false;
        }
        let Some(armed) = self
            .paint
            .present
            .as_deref()
            .and_then(crate::present::PresentBridge::armed_pose_layer)
            .cloned()
        else {
            return false;
        };
        let Some(cert) = &armed.virtual_window else {
            return false;
        };
        if cert.commit_gen != self.commit.commit_gen()
            || self.commit.virtuals.values().any(|v| v.has_stale_extents())
        {
            return false;
        }
        let Some(st) = self.scroll.scrolls.get(&armed.root_node) else {
            return false;
        };
        let (sx, mut sim_y, max_y) = (st.x.offset, st.offset, st.max.max(0.0));
        let Some(cold) = self.frame.pending.cold() else {
            return false;
        };
        for r in &cold.scroll_offsets {
            let Some(vi) = self.scroll_viewport_on(&r.key, false, true) else {
                return false;
            };
            if self.tree.nodes[vi].id != armed.root_node {
                return false;
            }
            let Some(raw_y) = r.y else { return false };
            if !raw_y.is_finite() {
                return false;
            }
            sim_y = if r.relative {
                let n = sim_y + raw_y;
                if !n.is_finite() {
                    return false;
                }
                n.clamp(0.0, max_y)
            } else {
                raw_y.clamp(0.0, max_y)
            };
        }
        if hooks::paint::verify_armed_virtual_window_live_for_slide(self, &armed, Some((sx, sim_y))).is_err()
            || self.commit.eager_scroll_cull.needs_materialize_at(armed.root_node, sim_y as f32)
            || !hooks::paint::viewport_allows_pose_only_scroll(self, armed.root_node)
            || !armed.painted_coverage.covers_scroll_offset(
                rune_motion::Vec2::new(sx as f32, sim_y as f32),
                armed.base_bounds.size(),
            )
        {
            return false;
        }
        let reqs = self.frame.pending.take_cold(|cold| &mut cold.scroll_offsets);
        self.scroll_to_offsets(app, reqs);
        self.paint
            .present
            .as_deref()
            .is_some_and(|b| b.armed_pose_layer().is_some() && b.has_pending_pose_wheel())
    }

    /// The last frame no longer shows the window: state, its size or queued input changed since.
    #[doc(hidden)] pub fn stale(&self) -> bool {
        self.needs_commit()
            || self.commit.relayout
            || self.paint.repaint_pending
            || self.mounts_pending()
            || !self.frame.queue.is_empty()
            || hooks::paint::image_resume_pending(&self.paint)
    }

    /// Whether layout callbacks, a drawn-rect live write, or a pending commit/relayout are
    /// waiting for another pass. Used by headless `--settle` to stop early once layout settles.
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn layout_settle_pending(&self) -> bool {
        self.needs_commit()
            || self.commit.relayout
            || self.paint.drawn_rect_wrote
            || self.mounts_pending()
            || self.frame.queue.iter().any(|a| {
                matches!(
                    a,
                    Action::Layout(..)
                        | Action::ScreenLayout(..)
                        | Action::DrawnLayout(..)
                        | Action::Visible(..)
                        | Action::Intersection(..)
                        | Action::VisibleRows(..)
                        | Action::FullyVisibleRows(..)
                        | Action::VisibleRowsDetail(..)
                        | Action::AtBottom(..)
                        | Action::ScrollSnap(..)
                        | Action::GrowthSettled(..)
                        | Action::AnimComplete { .. }
                        | Action::FarFromBottom(..)
                        | Action::NearTop(..)
                )
            })
    }

    /// Runs up to `max_passes` zero-dt passes while [`Self::layout_settle_pending`] holds,
    /// returning the passes run and the latest animating flag.
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn settle_layout_passes(
        &mut self,
        app: &mut dyn AppDriver,
        max_passes: usize,
    ) -> (usize, Option<bool>) {
        let mut animating = None;
        for pass in 0..max_passes {
            if !self.layout_settle_pending() {
                return (pass, animating);
            }
            animating = Some(self.frame(app, 0.0));
        }
        (max_passes, animating)
    }

    /// A live-edit patch arrived that the next frame hasn't rebuilt the view with yet.
    #[doc(hidden)] pub fn patch_pending(&self) -> bool {
        self.frame.hot_pending()
    }

    /// Custom element shaders emitted for the current frame's `instances`.
    #[inline]
    #[doc(hidden)] pub fn element_shaders(&self) -> &[crate::render::ElementShaderDraw] {
        self.paint.element_shaders()
    }
    /// Linear-gradient alpha masks emitted for the current frame's `instances`.
    #[inline]
    #[doc(hidden)] pub fn layer_masks(&self) -> &[crate::render::LayerMaskDraw] {
        self.paint.layer_masks()
    }
    #[doc(hidden)] pub fn layer_motion_blurs(&self) -> &[crate::render::LayerMotionBlurDraw] {
        self.paint.layer_motion_blurs()
    }
    #[doc(hidden)] pub fn layer_scroll_fade_blurs(&self) -> &[crate::render::LayerScrollFadeBlurDraw] {
        self.paint.layer_scroll_fade_blurs()
    }
    #[inline]
    #[doc(hidden)] pub fn layer_drop_shadows(&self) -> &[crate::render::LayerDropShadowDraw] {
        self.paint.layer_drop_shadows()
    }
    #[doc(hidden)] pub fn backdrop_filters(&self) -> &[crate::render::BackdropFilterDraw] {
        self.paint.backdrop_filters()
    }
    #[doc(hidden)] pub fn effect_backdrops(&self) -> &[crate::render::EffectBackdropDraw] {
        self.paint.effect_backdrops()
    }
    #[inline]
    #[doc(hidden)] pub fn presence_blur_cohort(&self) -> &[crate::render::BlurCohortSlot] {
        self.paint.presence_blur_cohort()
    }

    /// Marks app state changed outside a handler (the next frame re-runs the view).
    pub fn invalidate(&mut self) {
        self.commit.dirty = true;
    }

    /// Enables recording `Tracked` and `Selector` reads during each committing root `view()`
    /// rebuild so shared-state web islands skip unrelated mutations without a manual selector.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn enable_view_reads(&mut self) {
        self.commit.record_view_reads = true;
    }

    /// Whether the last committing root `view()` recorded at least one `Tracked` cell or
    /// `Selector` dependency and every recorded dependency still holds.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn view_reads_unchanged(&self) -> bool {
        self.commit
            .view_reads
            .as_ref()
            .is_some_and(|reads| reads.has_tracked() && reads.hold())
    }

    /// Invalidates retained text/paint caches alongside commit dirty state so a mid-frame or
    /// post-paint glyph atlas eviction rebuilds fresh glyph quads on the next frame.
    #[doc(hidden)] pub fn invalidate_rendered_text(&mut self) {
        hooks::paint::invalidate_keep_and_idle(&mut self.paint, true);
        self.invalidate();
    }

    /// Invalidates the text atlas for a recreated renderer/surface, also invalidating cached
    /// runtime instances and retained paint caches when the atlas or GPU-backed outlines reset.
    #[doc(hidden)] pub fn invalidate_text_atlas(&mut self) {
        let before = (
            self.text.atlas.clock(),
            self.text.atlas.outlines.generation(),
            self.text.atlas.resets(),
        );
        self.text.atlas.invalidate();
        if (
            self.text.atlas.clock(),
            self.text.atlas.outlines.generation(),
            self.text.atlas.resets(),
        ) != before
        {
            self.invalidate_rendered_text();
        }
    }

    /// Lands every track before the next frame: growth, reveals and follow-the-end (guarantee 8,
    /// for returning to a session).
    pub fn settle_all(&mut self) {
        self.commit.request_settle();
        self.commit.dirty = true;
    }

    /// Lands running motion, growth and reveals before the next frame when a window or overlay
    /// uncovers, unhides or restores, keeping any scrolled-up `stick_bottom` viewport at the
    /// reader's position instead of re-pinning it to the bottom.
    #[doc(hidden)] pub fn settle_reveal(&mut self) {
        self.commit.request_reveal_settle();
        self.commit.dirty = true;
    }

    /// Advances animation time by `dt` real seconds, runs queued handlers, re-runs the view only
    /// if state changed, steps `Scene`, growth, scroll and reveals, and builds this frame's
    /// instances.
    #[doc(hidden)] pub fn frame(&mut self, app: &mut dyn AppDriver, dt: f64) -> bool {
        self.frame_split(app, 0.0, dt)
    }

    /// One frame in one pass that steps `catch_up + dt` seconds. Motion already running advances
    /// `catch_up` before this frame's handlers and commit, so they retarget it from its pose at
    /// the frame's time. Then everything, including what the commit started, steps `dt`. A late
    /// frame or a sleeping host's gap belongs to old tracks, never to targets first observed
    /// on this frame.
    /// Begins an outer frame scope across both `FrameState` and `TextSystem` (suppressing
    /// `TextSystem::end_commit` fallback retirement and capping retirement to one slice per
    /// outer frame). Returns `true` when this call owns the scope.
    #[inline]
    #[doc(hidden)] pub fn begin_outer_frame_scope(&mut self) -> bool {
        if !self.frame.begin_outer_frame() {
            return false;
        }
        self.text.begin_runtime_frame();
        true
    }

    /// Ends the outer frame scope started by [`Self::begin_outer_frame_scope`].
    #[inline]
    #[doc(hidden)] pub fn end_outer_frame_scope(&mut self) {
        self.text.end_runtime_frame();
        self.frame.end_outer_frame();
    }

    #[doc(hidden)] pub fn frame_split(&mut self, app: &mut dyn AppDriver, catch_up: f64, dt: f64) -> bool {
        struct Guard<'a> {
            core: &'a mut RuntimeCore,
            owned: bool,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                if self.owned {
                    self.core.end_outer_frame_scope();
                }
            }
        }
        let owned = self.begin_outer_frame_scope();
        let guard = Guard { core: self, owned };
        guard.core.frame_split_inner(app, catch_up, dt)
    }

    fn frame_split_inner(&mut self, app: &mut dyn AppDriver, catch_up: f64, dt: f64) -> bool {
        // Like a native shell: the logical clock follows host time (timers, poll), while
        // animations step by the frame's own dt, so idle time never lands on a fresh commit.
        let elapsed = catch_up + dt;
        // Preserve decode duration across zero-delta settle passes within the same frame; only
        // clear unconsumed decode time when advancing to a fresh non-zero time step.
        if elapsed > 0.0 {
            self.paint.video_decode_ms = 0.0;
        }
        self.motion.clear_handovers();
        let _ = self.take_share_answers();
        let _ = self.take_open_with_results();
        let _ = self.take_trash_answers();
        // A coarse headless step still polls at its timer deadlines, independent of FPS, as an
        // idle window wakes for them. Like a window's timer floor (`window::timer_deadline`),
        // a poll comes at most once a frame interval and takes every deadline due by then, so
        // wakes that polls keep asking for collapse instead of each adding a poll per frame.
        // Input queued for the requested frame stays at that frame's timestamp. The catch-up
        // is the earliest part of the step.
        let target = self.clock + elapsed;
        if self.wall_start.is_none() && self.timer_step(target).is_some() {
            // Immediate hover changes and observer reports already queued before this step
            // belong to prior layout, paint, scroll, or pointer state rather than input timed
            // at `target`. Deliver them first so a timer sub-step cannot queue a newer report
            // ahead of an older held one.
            let mut input = Vec::new();
            for q in std::mem::take(&mut self.frame.queue) {
                if matches!(
                    q.action,
                    Action::HoverChange(..)
                        | Action::PressingChange(..)
                        | Action::LinkHover(..)
                        | Action::TextHoverOffset(..)
                        | Action::HoverFocus(..)
                        | Action::Layout(..)
                        | Action::ScreenLayout(..)
                        | Action::DrawnLayout(..)
                        | Action::Visible(..)
                        | Action::Intersection(..)
                        | Action::VisibleRows(..)
                        | Action::FullyVisibleRows(..)
                        | Action::VisibleRowsDetail(..)
                        | Action::AtBottom(..)
                        | Action::ScrollSnap(..)
                        | Action::FarFromBottom(..)
                        | Action::NearTop(..)
                        | Action::SelectionChange(..)
                        | Action::AnimComplete { .. }
                ) || (!q.input && matches!(q.action, Action::Hover(..)))
                {
                    self.frame.queue.push_queued(q);
                } else {
                    input.push(q);
                }
            }
            let mut catch_up = catch_up;
            while let Some(at) = self.timer_step(target) {
                let step = at - self.clock;
                let old = step.min(catch_up);
                catch_up -= old;
                self.frame_step(app, step, old, step - old);
            }
            self.frame.queue.extend(input);
            let step = target - self.clock;
            let old = step.min(catch_up);
            let animating = self.frame_step(app, step, old, step - old);
            self.host.announcement.seal_frame();
            return self.finish_scene_setup(app, animating);
        }
        let animating = self.frame_step(app, elapsed, catch_up, dt);
        self.host.announcement.seal_frame();
        self.finish_scene_setup(app, animating)
    }

    /// When a headless step toward `target` stops early for a timer: the next deadline, but no
    /// sooner than a frame interval after the last poll. None when the step's own poll at
    /// `target` takes everything due.
    #[doc(hidden)] pub fn timer_step(&self, target: f64) -> Option<f64> {
        let deadline = self.timer_step_wake_deadline()?;
        let at = deadline.max(self.clock + crate::window::TIMER_FRAME.as_secs_f64());
        (at < target).then_some(at)
    }

    /// Per-frame memo and paint-keep cache hit/miss counts from the latest frame step.
    #[inline]
    #[doc(hidden)] pub fn cache_counts(&self) -> crate::FrameCacheCounts {
        self.frame.cache_counts
    }

    /// Cumulative paint-keep reuse, build-path, and gated miss-reason totals tagged with this
    /// runtime's internal producer identity.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), not(target_arch = "wasm32"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn fast_path_paint_keep_snapshot(&self) -> crate::frame::stage::PaintKeepFastPathSnapshot {
        hooks::paint::paint_keep_stats(&self.paint)
            .with_producer(self.host.companion.runtime_id())
    }

    /// Cumulative GPU pose-only scroll telemetry tagged with this runtime's internal producer identity.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), not(target_arch = "wasm32"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn fast_path_pose_snapshot(&self) -> crate::frame::stage::PoseFastPathSnapshot {
        crate::frame::stage::PoseFastPathSnapshot::new(
            self.host.companion.runtime_id(),
            hooks::paint::present_pose_telemetry(self),
        )
    }

    /// Canonical execution path recorded by the latest runtime frame step.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), not(target_arch = "wasm32"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn last_frame_exec_path(&self) -> crate::frame::stage::FrameExecPath {
        hooks::paint::last_frame_exec_path(&self.paint)
    }

    /// Number of paint passes (`build()`) executed by the latest runtime frame step (`0` on idle
    /// paint skips and shape splices, `1` on normal builds, `2+` on double builds or retries).
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), not(target_arch = "wasm32"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn last_frame_paint_passes(&self) -> u8 {
        hooks::paint::last_frame_paint_passes(&self.paint)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn keep_track_reasons(&self) -> bool {
        hooks::paint::keep_track_reasons(&self.paint)
    }

    /// Brackets `FrameStage::Poll` around the initial app `poll()` pass.
    #[inline(never)]
    #[doc(hidden)] pub fn poll_frame_staged(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        frame_had_input: bool,
        ran: &mut bool,
        ran_shared: &mut bool,
        why: &mut u16,
    ) {
        let _poll = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Poll);
        self.run_frame_poll(app, tx, frame_had_input, ran, ran_shared, why);
    }

    /// Brackets `FrameStage::Poll` around the playground `poll()` pass.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn poll_playground_staged(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        ran: &mut bool,
        ran_shared: &mut bool,
        why: &mut u16,
    ) {
        let _poll = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Poll);
        let mut one = self.transaction(app);
        let clock = self.clock;
        if self.poll_playground(app, clock, &mut one) {
            *ran = true;
            self.commit.note_state_mutated();
            if !one.stays_local() {
                *ran_shared = true;
            }
            *why |= CommitWhy::POLL;
        }
        merge(tx, one);
    }

    /// Brackets `FrameStage::Poll` around follow-up app `poll()` rounds when a follow-up poll is due.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn poll_follow_ups_staged(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        ran: &mut bool,
        ran_shared: &mut bool,
        ran_layout: &mut bool,
        why: &mut u16,
        pointer_hover: &mut bool,
        handler_ran: &mut bool,
        frame_had_input: &mut bool,
        #[cfg(debug_assertions)] ran_other: &mut bool,
    ) {
        let _poll = if !self.commit.panic.caught_in_frame() && (*handler_ran || tx.request_poll) {
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Poll)
        } else {
            crate::frame::stage::StageGuard::default()
        };
        self.run_poll_follow_ups(
            app,
            tx,
            ran,
            ran_shared,
            ran_layout,
            why,
            pointer_hover,
            handler_ran,
            frame_had_input,
            #[cfg(debug_assertions)]
            ran_other,
        );
    }

    /// Finalizes cumulative `PaintKeepFastPathSnapshot` totals and fills default execution-path
    /// classification (`RetainedSplice`, `Commit`, or `PaintKeep`) when no specialized producer
    /// (`ShapeSplice`, `IdlePaintSkip`, `DoubleBuildShape`, `RetainedRetry`) already claimed it.
    #[doc(hidden)] pub fn finish_keep_frame_telemetry(
        &mut self,
        committed: bool,
        retained_spliced: bool,
        view_committed: bool,
        paint_hits: u32,
        paint_misses: u32,
    ) {
        hooks::paint::finish_frame_telemetry(
            &mut self.paint,
            committed,
            retained_spliced,
            view_committed,
            paint_hits,
            paint_misses,
        );
    }

    /// Carries out a deferred `Tx::cancel_pointer` once its calling handler or poll has
    /// returned: ends pointer capture/hover without re-entrancy and delivers the cancelled
    /// `Phase::Up` drag and hover-leave actions in this same frame. Returns whether a held
    /// drag was cancelled.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn flush_cancel_pointer(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        ran: &mut bool,
        ran_shared: &mut bool,
        why: &mut u16,
        handler_ran: &mut bool,
        #[cfg(debug_assertions)] ran_other: &mut bool,
    ) -> bool {
        if tx.cold().is_none_or(|c| !c.cancel_pointer && c.handoff_drag_out.is_none()) {
            return false;
        }
        self.flush_cancel_pointer_cold(
            app, tx, ran, ran_shared, why, handler_ran,
            #[cfg(debug_assertions)] ran_other,
        )
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn flush_cancel_pointer_cold(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        ran: &mut bool,
        ran_shared: &mut bool,
        why: &mut u16,
        handler_ran: &mut bool,
        #[cfg(debug_assertions)] ran_other: &mut bool,
    ) -> bool {
        if !tx.take_cold(|cold| &mut cold.cancel_pointer) {
            self.flush_handoff_drag_out(
                app,
                tx,
                ran,
                ran_shared,
                why,
                handler_ran,
                #[cfg(debug_assertions)]
                ran_other,
            );
            return false;
        }
        drop(tx.take_cold(|cold| &mut cold.handoff_drag_out));
        let had_drag = self
            .pointer
            .press_held()
            .is_some_and(|h| h.drag_handler.is_some());
        let start = self.frame.queue.len();
        self.pointer.cancelled_gesture_owners = self.cancel_pointer_unended();
        self.pointer.mark_gesture_arena_cancelled_through();
        self.pointer.cancel_pointer_seq = self.pointer.cancel_pointer_seq.wrapping_add(1);
        let queued = self.frame.queue.split_off(start);
        for q in queued {
            let _input = crate::input::time::scope(q.at);
            #[cfg(debug_assertions)]
            let checks = self.frame.live_checks();
            let res = self.run_action(app, q.action, q.press_activation, q.mods_snapshot, tx);
            #[cfg(debug_assertions)]
            let non_live = res.ran && checks == self.frame.live_checks();
            #[cfg(not(debug_assertions))]
            let non_live = res.ran;
            #[cfg(debug_assertions)]
            {
                *ran_other |= non_live;
            }
            *handler_ran |= non_live;
            *ran_shared |= res.shared;
            if res.ran {
                *ran = true;
                *why |= if q.input {
                    CommitWhy::INPUT
                } else {
                    CommitWhy::DIRTY
                };
            }
            self.run_pick_reads(app, tx);
        }
        if tx.take_cold(|cold| &mut cold.cancel_pointer) {
            self.cancel_pointer();
        }
        had_drag && !self.pointer.pressing()
    }

    /// Lands a host settle for the tree as it stands before this frame's input, then lets the
    /// input's own commit animate what it changes. `apply` clears the settle latch as this
    /// commit applies it: the settle is spent here, so nothing is deferred or dropped.
    #[cold]
    #[inline(never)]
    fn settle_before_input(&mut self, app: &mut dyn AppDriver, tx: &mut Tx, why: &mut u16) {
        let deferred = EndOfFrameRequests::take_from(tx);
        self.latch_requests(app, tx);
        deferred.restore_into(tx);
        let tracing = self.tracing();
        self.motion.capture_flights(
            &self.tree,
            self.tree.geom(&self.commit.layout),
            &mut self.paint,
            &mut self.text,
            self.env.scale,
            self.viewport,
            self.t,
            tracing,
            tx,
        );
        match self.commit.pending_settle() {
            commit::PendingSettle::PinBottom => tx.settle(),
            commit::PendingSettle::KeepScroll => {
                tx.commit = tx.commit.merge(Commit::SettleKeepScroll)
            }
            commit::PendingSettle::None => {}
        }
        self.settled |= tx.commit.lands();
        self.capture_keeps(tx);
        // `settle_all` marks the tree dirty too, and this commit carries that change.
        self.commit_for(app, tx, *why | CommitWhy::SETTLE | CommitWhy::DIRTY);
        self.apply_keeps(app);
        // Scroll requests queued before the input resolve under the settle, as the poll split's
        // do, rather than gliding on the input's own animated commit.
        self.finish_scroll_requests(app, tx, false);
        // The input below starts from the settled tree, as it would on any other frame.
        tx.commit = Commit::Animate;
        tx.unprompted = false;
        tx.asked_motion = false;
        tx.clear_commit_asks();
        tx.motion = None;
        tx.color_motion = None;
        tx.follow_edge = false;
        *why = 0;
    }

    /// A picture sizing a side from its image changed shape (decoded, or a stream resized).
    /// The next commit lays those pictures out at once, whatever else it animates.
    #[doc(hidden)] pub fn pixel_aspect_changed(&mut self) -> bool {
        for n in &mut self.tree.nodes {
            if let Some(rare) = n
                .cold
                .get_mut_if_some()
                .and_then(|c| c.rare.get_mut_if_some())
                && let (Some(ratio), Some(pixels)) = (&mut rare.pixel_aspect, &n.vis.pixels)
            {
                let now = pixel_ratio(pixels);
                if now != *ratio {
                    self.tree.aspect_snap.push(n.id);
                }
                *ratio = now;
            }
        }
        !self.tree.aspect_snap.is_empty()
    }
}
