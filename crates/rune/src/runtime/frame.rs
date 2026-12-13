//! Frame loop, clocks, wake deadlines, request latching and motion/paint-order stepping.
use super::*;

pub(in crate::runtime) mod drain;
mod hidden;
mod host_bridge;
pub(in crate::runtime) mod idle_paint;
mod latch;
mod motion;
mod mount;
pub(in crate::runtime) mod scene_setup;
mod step;
mod wakes;

/// Side effects collected across a frame (`open_urls`, `open_paths`, `haptics`) and committed
/// once at the end of [`RuntimeCore::frame`] so they align with the presented frame.
#[derive(Default)]
pub(in crate::runtime) struct EndOfFrameRequests {
    pub open_urls: Vec<crate::open_url::Link>,
    pub open_paths: Vec<crate::open_path::PathRequest>,
    pub look_ups: Vec<crate::look_up::PendingLookUp>,
    pub haptics: Vec<crate::Haptic>,
}

impl EndOfFrameRequests {
    #[inline]
    pub(in crate::runtime) fn take_from(tx: &mut Tx) -> Self {
        let Some(cold) = tx.cold.as_deref_mut() else {
            return Self::default();
        };
        Self {
            open_urls: std::mem::take(&mut cold.open_urls),
            open_paths: std::mem::take(&mut cold.open_paths),
            look_ups: std::mem::take(&mut cold.look_ups),
            haptics: std::mem::take(&mut cold.haptics),
        }
    }

    #[inline]
    pub(in crate::runtime) fn extend_from(&mut self, tx: &mut Tx) {
        let Some(cold) = tx.cold.as_deref_mut() else {
            return;
        };
        self.open_urls.extend(std::mem::take(&mut cold.open_urls));
        self.open_paths.extend(std::mem::take(&mut cold.open_paths));
        self.look_ups.extend(std::mem::take(&mut cold.look_ups));
        self.haptics.extend(std::mem::take(&mut cold.haptics));
    }

    pub(in crate::runtime) fn extend(&mut self, other: Self) {
        self.open_urls.extend(other.open_urls);
        self.open_paths.extend(other.open_paths);
        self.look_ups.extend(other.look_ups);
        self.haptics.extend(other.haptics);
    }

    pub(in crate::runtime) fn restore_into(self, tx: &mut Tx) {
        if self.open_urls.is_empty()
            && self.open_paths.is_empty()
            && self.look_ups.is_empty()
            && self.haptics.is_empty()
        {
            return;
        }
        let cold = tx.cold_mut();
        cold.open_urls.extend(self.open_urls);
        cold.open_paths.extend(self.open_paths);
        cold.look_ups.extend(self.look_ups);
        cold.haptics.extend(self.haptics);
    }
}

impl RuntimeCore {
    /// The last committed frame is out of date: state changed (an update, poll or handler), or
    /// one asked for a scroll or text flight that waits for the next frame.
    pub(crate) fn needs_commit(&self) -> bool {
        self.commit.dirty
            || self.frame.pending.frame_work()
            || self.patch_pending()
            || self.commit.retained.has_pending_live()
    }

    /// The last frame no longer shows the window: state, its size or queued input changed since.
    pub(crate) fn stale(&self) -> bool {
        self.needs_commit()
            || self.commit.relayout
            || !self.frame.queue.is_empty()
            || self.paint.fast.image_resume_pending
    }

    /// Whether layout callbacks, a drawn-rect live write, or a pending commit/relayout are
    /// waiting for another pass. Used by headless `--settle` to stop early once layout settles.
    pub(crate) fn layout_settle_pending(&self) -> bool {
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
    pub(crate) fn settle_layout_passes(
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
    pub(crate) fn patch_pending(&self) -> bool {
        self.frame.hot_pending()
    }

    /// Custom element shaders emitted for the current frame's `instances`.
    #[inline]
    pub(crate) fn element_shaders(&self) -> &[crate::render::ElementShaderDraw] {
        self.paint.element_shaders()
    }
    /// Linear-gradient alpha masks emitted for the current frame's `instances`.
    #[inline]
    pub(crate) fn layer_masks(&self) -> &[crate::render::LayerMaskDraw] {
        self.paint.layer_masks()
    }
    pub(crate) fn layer_motion_blurs(&self) -> &[crate::render::LayerMotionBlurDraw] {
        self.paint.layer_motion_blurs()
    }
    pub(crate) fn layer_scroll_fade_blurs(&self) -> &[crate::render::LayerScrollFadeBlurDraw] {
        self.paint.layer_scroll_fade_blurs()
    }
    #[inline]
    pub(crate) fn layer_drop_shadows(&self) -> &[crate::render::LayerDropShadowDraw] {
        self.paint.layer_drop_shadows()
    }
    pub(crate) fn backdrop_filters(&self) -> &[crate::render::BackdropFilterDraw] {
        self.paint.backdrop_filters()
    }
    #[inline]
    pub(crate) fn presence_blur_cohort(&self) -> &[crate::render::BlurCohortSlot] {
        self.paint.presence_blur_cohort()
    }

    /// Marks app state changed outside a handler (the next frame re-runs the view).
    pub fn invalidate(&mut self) {
        self.commit.dirty = true;
    }

    /// Enables recording `Tracked` and `Selector` reads during each committing root `view()`
    /// rebuild so shared-state web islands skip unrelated mutations without a manual selector.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn enable_view_reads(&mut self) {
        self.commit.record_view_reads = true;
    }

    /// Whether the last committing root `view()` recorded at least one `Tracked` cell or
    /// `Selector` dependency and every recorded dependency still holds.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn view_reads_unchanged(&self) -> bool {
        self.commit
            .view_reads
            .as_ref()
            .is_some_and(|reads| reads.has_tracked() && reads.hold())
    }

    /// Invalidates the text atlas for a recreated renderer/surface, also invalidating cached
    /// runtime instances when GPU-backed outlines had to reset.
    pub(crate) fn invalidate_text_atlas(&mut self) {
        let outlines_before = self.text.atlas.outlines.generation();
        self.text.atlas.invalidate();
        if self.text.atlas.outlines.generation() != outlines_before {
            self.invalidate();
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
    pub(crate) fn settle_reveal(&mut self) {
        self.commit.request_reveal_settle();
        self.commit.dirty = true;
    }

    /// Advances animation time by `dt` real seconds, runs queued handlers, re-runs the view only
    /// if state changed, steps `Scene`, growth, scroll and reveals, and builds this frame's
    /// instances.
    pub(crate) fn frame(&mut self, app: &mut dyn AppDriver, dt: f64) -> bool {
        self.frame_split(app, 0.0, dt)
    }

    /// One frame in one pass that steps `catch_up + dt` seconds. Motion already running advances
    /// `catch_up` before this frame's handlers and commit, so they retarget it from its pose at
    /// the frame's time. Then everything, including what the commit started, steps `dt`. A late
    /// frame or a sleeping host's gap belongs to old tracks, never to targets first observed
    /// on this frame.
    pub(crate) fn frame_split(&mut self, app: &mut dyn AppDriver, catch_up: f64, dt: f64) -> bool {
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
    pub(super) fn timer_step(&self, target: f64) -> Option<f64> {
        let deadline = self.timer_step_wake_deadline()?;
        let at = deadline.max(self.clock + crate::window::TIMER_FRAME.as_secs_f64());
        (at < target).then_some(at)
    }

    /// Per-frame memo and paint-keep cache hit/miss counts from the latest frame step.
    #[inline]
    pub(crate) fn cache_counts(&self) -> crate::FrameCacheCounts {
        self.frame.cache_counts
    }

    /// Carries out a deferred `Tx::cancel_pointer` once its calling handler or poll has
    /// returned: ends pointer capture/hover without re-entrancy and delivers the cancelled
    /// `Phase::Up` drag and hover-leave actions in this same frame. Returns whether a held
    /// drag was cancelled.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn flush_cancel_pointer(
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
        self.cancel_pointer();
        self.pointer.mark_gesture_arena_cancelled_through();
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
    fn settle_before_input(&mut self, app: &mut dyn AppDriver, tx: &mut Tx, why: &mut u16) {
        let deferred = EndOfFrameRequests::take_from(tx);
        self.latch_requests(app, tx);
        deferred.restore_into(tx);
        let tracing = self.tracing();
        self.motion.capture_flights(
            &self.tree,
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
    pub(super) fn pixel_aspect_changed(&mut self) -> bool {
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
