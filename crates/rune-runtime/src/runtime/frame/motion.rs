//! Per-frame motion stepping, delayed-motion wakes, loop visibility and layer paint order.
use super::*;

#[doc(hidden)] pub mod cold;

pub(super) const SCROLL_TELL_PENDING: u8 = 0x80;
const SCROLL_TELL_CAP: u8 = 4;

impl RuntimeCore {
    /// Effective reduced-motion flag from the last commit (seeded from
    /// [`Self::set_system_reduced_motion`] and optionally overridden by [`Cx::reduced_motion`]).
    #[inline]
    pub fn reduced_motion(&self) -> bool {
        self.reduced_motion
    }

    #[inline]
    pub(crate) fn scroll_tell_pending(&self) -> bool {
        self.scroll.tell_followups & SCROLL_TELL_PENDING != 0
    }

    /// Effective animation time scale from the last commit (`1.0` by default, configured via
    /// [`Cx::time_scale`] in `0.0..=8.0`).
    #[inline]
    pub fn time_scale(&self) -> f32 {
        self.time_scale
    }

    /// frame-profile: the paths of drawn nodes whose loop is running, which wake the window.
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub fn fp_loops(&self) -> Vec<String> {
        self.tree
            .walk_nodes()
            .filter(|(i, n)| {
                n.looping.is_some()
                    && self.paint.was_seen(*i, false)
                    && self.motion.loop_track(n.id).is_some_and(|l| {
                        !l.held_still(self.scene.store().node_time(n.id), self.reduced_motion)
                    })
            })
            .map(|(_, n)| n.path.to_string())
            .collect()
    }

    /// Whether a drawn node's loop runs (a spinner or animated SVG icon): what a window shows
    /// would fall behind it while the window draws nothing. A loop reduced motion holds doesn't
    /// run; an essential one does.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[doc(hidden)] pub fn loops_shown(&self) -> bool {
        (!self.reduced_motion && self.paint.animated_icons_shown())
            || self.paint.shader_clocks_active()
            || self.edit.caret_blink.is_pulsing()
            || self.tree.walk_nodes().any(|(i, n)| {
                n.looping.is_some()
                    && self.paint.was_seen(i, false)
                    && self.motion.loop_runs(
                        n.id,
                        self.scene.store().node_time(n.id),
                        self.reduced_motion,
                    )
            })
    }

    /// Cap the wake rate (Hz) used when `El::reveal` word fades are the only active animation
    /// (`0.0`, default = full display rate; positive finite values clamp to at least `1.0` Hz,
    /// non-positive or non-finite values normalize to `0.0`).
    #[inline]
    pub fn set_reveal_fps(&mut self, fps: f32) {
        self.motion.set_reveal_fps(fps);
    }

    /// Wake-rate cap (Hz) used when `El::reveal` word fades are the only active animation, or
    /// `0.0` for uncapped display rate.
    #[inline]
    pub fn reveal_fps(&self) -> f32 {
        self.motion.reveal_fps()
    }

    /// Wakes when a delayed start at animation time `at` comes due, on the loops' wake: the
    /// frame then runs at exactly that time, however long the host slept. A hidden window
    /// sleeps through it; showing it settles.
    fn wake_for_motion(&mut self, at: f64) {
        self.paint.note_cycle_other_deadline();
        if !self.frame.live.visible() || self.time_scale <= 0.0 {
            return;
        }
        let wake = self.clock + (at - self.t).max(0.0) / self.time_scale as f64;
        self.motion.arm_loop_wake(wake, at);
    }

    /// Wakes for a paced animated SVG icon without marking `cycles.mixed`, so icon-only wakes take
    /// the zero-paint-walk `loop_step` / `arm_loop` fast path.
    #[doc(hidden)] pub fn wake_for_icon_anim(&mut self, at: f64) {
        if !self.frame.live.visible() || self.time_scale <= 0.0 {
            return;
        }
        let wake = self.clock + (at - self.t).max(0.0) / self.time_scale as f64;
        self.motion.arm_loop_wake(wake, at);
    }

    /// Wakes for a discrete hard-blink caret toggle at logical clock `due` without marking
    /// `cycles.mixed`, so quiet loop frames and `loop_step` continue running while `clock < due`
    /// and decline to an ordinary frame once `due` arrives.
    #[doc(hidden)] pub fn wake_for_caret_blink(&mut self, due: f64) {
        if !self.frame.live.visible() || self.time_scale <= 0.0 {
            return;
        }
        let building = self.paint.in_paint_build.get();
        if building && self.paint.native_carets && !self.paint.gpu_caret_blink {
            self.paint.caret_blink_wake_due =
                Some(self.paint.caret_blink_wake_due.map_or(due, |d| d.min(due)));
            return;
        }
        if !building && self.paint.caret_offloaded() {
            return;
        }
        let at = self.t + (due - self.clock).max(0.0) * self.time_scale as f64;
        self.motion.arm_loop_wake(due, at);
    }

    /// Wakes for the next frame of a tooltip fade on the independent runtime clock `due`, even
    /// when `time_scale == 0.0`, without inserting an unkeyed poll timer into `frame.wake_deadlines`.
    #[doc(hidden)] pub fn wake_for_tooltip_fade(&mut self, due: f64) {
        self.paint.note_cycle_other_deadline();
        if !self.frame.live.visible() {
            return;
        }
        let at = self.t + (due - self.clock).max(0.0) * self.time_scale.max(0.0) as f64;
        self.motion.arm_loop_wake(due, at);
    }

    /// Arms or slides the dedicated scroll hover/nudge hold wake (`scroll_hold_wake`) without
    /// disturbing unrelated caret-blink, ambient-loop, or animated-image wakes.
    #[doc(hidden)] pub fn wake_for_scroll_hold(&mut self, due: Option<f64>) {
        let Some(due) = due else {
            self.motion.set_scroll_hold_wake(None);
            return;
        };
        if !self.frame.live.visible() || self.time_scale <= 0.0 {
            self.motion.set_scroll_hold_wake(None);
            return;
        }
        let at = self.t + (due - self.clock).max(0.0) * self.time_scale as f64;
        let wake = self.clock + (at - self.t).max(0.0) / self.time_scale as f64;
        self.motion.set_scroll_hold_wake(Some((wake, at)));
    }

    #[doc(hidden)] pub fn catch_up_motion(&mut self, dt: f64) {
        let step = dt * self.time_scale as f64;
        self.t += step;
        self.scene.set_time(self.t);
        self.motion.add_caught_up(step as f32);
        self.step_growth(step as f32);
        self.step_scroll_by(step as f32, true);
    }

    #[doc(hidden)] pub fn finish_live_size_in_motion(
        &mut self,
        app: &mut dyn AppDriver,
        res: commit::live_size::LiveSizeResult,
        animating: &mut bool,
        sources: &mut u16,
    ) -> bool {
        if res.needs_virtual_commit {
            self.commit_virtual_scroll(app, &Tx::default());
        }
        if res.relaid_out { self.restore_reflow_caret(app, None); }
        if res.layout_reads_moved {
            *animating = true;
            *sources |= AnimSource::LIVE;
        }
        if res.relaid_out
            && self.scene.store().running()
            && self.scene.store().waiting_until().is_none()
        {
            *animating = true;
            *sources |= AnimSource::TRACKS;
        }
        res.relaid_out || res.needs_virtual_commit
    }

    #[doc(hidden)] pub fn sync_scroll_updates(
        &mut self,
        app: &mut dyn AppDriver,
        completions_queued: bool,
        sources: &mut u16,
        waits: &mut Option<f64>,
        animating: &mut bool,
    ) {
        let took = self.take_live_wake();
        if self.latch_live(took) {
            *sources |= AnimSource::LIVE;
        }
        let scroll_size = self.apply_live_sizes(app);
        if scroll_size.needs_virtual_commit {
            self.commit_virtual_scroll(app, &Tx::default());
        }
        if scroll_size.relaid_out { self.restore_reflow_caret(app, None); }
        if scroll_size.relaid_out || scroll_size.layout_reads_moved {
            *sources |= AnimSource::LIVE;
        }
        let running = self.scene.store().running();
        *waits = running
            .then(|| self.scene.store().waiting_until())
            .flatten();
        if running && waits.is_none() {
            *sources |= AnimSource::TRACKS;
        } else {
            *sources &= !AnimSource::TRACKS;
        }
        *animating = (*sources != 0) || completions_queued;
        self.scene.present();
    }

    #[cold]
    #[inline(never)]
    fn recommit_after_scroll_tell_cold(
        &mut self,
        app: &mut dyn AppDriver,
        completions_queued: bool,
        sources: &mut u16,
        waits: &mut Option<f64>,
        animating: &mut bool,
    ) -> bool {
        let mut pending_dirty = true;
        for _ in 0..crate::runtime::layout_read::PASSES {
            if !self.layout_feedback_open() {
                break;
            }
            self.count_layout_echo(true, false);
            let follow_tx = Tx {
                commit: if self.settled {
                    crate::el::Commit::SettleKeepScroll
                } else {
                    crate::el::Commit::Instant
                },
                preserve_scroll_slack: true, unprompted: self.commit.layout_seen.pending_unprompted_scroll_read || (!self.commit.layout_seen.is_empty() && self.layout_reads_moved_peek()),
                ..Tx::default()
            };
            self.commit.dirty = false;
            self.commit.set_state_unchanged(false);
            self.commit_for(app, &follow_tx, crate::runtime::CommitWhy::LAYOUT);
            self.apply_keeps(app);
            self.step_scroll(0.0);
            if std::mem::take(&mut self.scroll.clamp_pending)
                && !self.commit.virtuals.is_empty()
                && self.virtual_viewport_uncovered()
            {
                self.commit_uncovered_virtual_scroll_cold(app);
            }
            let dirty_before = self.commit.dirty;
            let reads_held = self.commit.record_view_reads && self.view_reads_unchanged();
            let retold = self.tell_scroll_offsets(true);
            pending_dirty = retold
                && ((!dirty_before && self.commit.dirty)
                    || (reads_held && !self.view_reads_unchanged()));
            if !pending_dirty {
                break;
            }
        }
        self.sync_scroll_updates(app, completions_queued, sources, waits, animating);
        hooks::paint::record_moved_slice(&mut self.paint, self.scene.paint_changed());
        hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
        self.commit.sync_scene_gauge(&self.scene);
        pending_dirty
    }

    #[doc(hidden)] pub fn step_motion(
        &mut self,
        app: &mut dyn AppDriver,
        dt: f64,
        instant_scroll: bool,
        observer_snaps: bool,
    ) -> bool {
        let _motion_stage =
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Motion);
        self.land_carried_interaction();
        if self.settled {
            self.settle_hover_tracks();
        }
        self.motion.loops_stepped();
        let manual = app
            .playground_mut()
            .map_or(0.0, crate::runtime::driver::PlaygroundDriver::take_step);
        let step = if manual > 0.0 {
            manual
        } else {
            dt * self.time_scale as f64
        };
        self.motion.begin_slack_step(step as f32);
        self.frame.set_last_dt(step);
        self.t += step;
        self.scene.set_time(self.t);
        if manual > 0.0 {
            self.motion.note_loop_clock_step(self.clock, self.t);
        }
        if self.scene.tracing() {
            self.trace_scene_nodes_cold();
        }
        self.motion.step_loops_into_scene_tree(
            &self.tree, self.tree.geom(&self.commit.layout),
            &mut self.scene,
            self.reduced_motion,
        );
        let nodes_gen = self.tree.nodes_gen();
        let nodes_len = self.tree.live_len();
        let present_count = self.tree.present_count();
        let gen_before = self.scene.presence_gen();
        let scratch = &self.commit.apply_scratch;
        // Relocated portals keep their old Scene parent until remove_now cascades.
        let prefix_present = !self.tree.has_portal
            && (scratch.prefix_present_scene_gen == Some((nodes_gen, gen_before))
                || (scratch.last_apply_scene_gen == Some(gen_before)
                    && scratch.prev_summary.matches(nodes_gen, present_count, nodes_len, self.tree.slot_cap(), self.tree.storage_ptr())));
        self.end_unseen_exits();
        let out = self.scene.frame();
        let (out_animating, exited) = (out.animating, !out.exited.is_empty());
        if prefix_present {
            self.commit.apply_scratch.prefix_present_scene_gen =
                Some((nodes_gen, self.scene.presence_gen()));
        }
        let mut animating = out_animating;
        // Tracks that only wait for a delayed start (`El::enter_delay`, `El::exit_delay`, a delayed `Anim`)
        // draw nothing new until it: sleep, and wake for it after the build.
        let mut waits = if animating {
            self.scene.store().waiting_until()
        } else {
            None
        };
        if waits.is_some() {
            animating = false;
        }
        let mut sources = if animating { AnimSource::TRACKS } else { 0 };
        if exited {
            self.prune_exited();
        }
        let mut live_size_ran = false;
        if self.frame.live_size_springs {
            let anim_size = self.apply_animated_live_sizes(app);
            live_size_ran =
                self.finish_live_size_in_motion(app, anim_size, &mut animating, &mut sources);
            if live_size_ran {
                self.scene.present();
            }
        }
        land_group_fades_tree(&mut self.scene, &mut self.tree);
        let shadow_landed = land_shadow_fades(
            &mut self.scene,
            &mut self.motion.retreating_shadows,
            &self.tree.node_index,
        );
        if !shadow_landed.is_empty() {
            self.paint.record_moved(shadow_landed.iter().copied());
        }
        let completions_queued = self.drain_motion_completions();
        animating |= completions_queued;
        let mut gate_flipped = self.motion.release_settled_gates(&self.scene);
        let (pruned, prune_flipped) = self
            .motion
            .prune_landed_flights(&self.scene, self.tracing());
        gate_flipped |= prune_flipped;
        if pruned {
            self.handle_pruned_flights_cold();
        }
        if gate_flipped {
            self.handle_gate_flipped_cold(app, &mut animating, &mut sources, &mut waits);
        }
        let mut source = |on: bool, bit: u16| {
            if on {
                sources |= bit;
            }
            on
        };
        let growth_anim = self.step_growth(step as f32);
        let mut scroll_anim = self.step_scroll(step as f32);
        let scroll_clamped = std::mem::take(&mut self.scroll.clamp_pending);
        self.settle_stick_bottom_stops(app);
        scroll_anim |= self.step_glide_reveal(app);
        // A hand scroll can stop before a launch reaches the visible window.
        // Release its offscreen row even when there is no further scroll.
        let release = pruned && self.commit.virtuals.iter().any(|(path, v)| self.motion.launches().has_expired_pin(path, v));
        if release || ((growth_anim || scroll_anim || scroll_clamped)
            && !self.commit.virtuals.is_empty()
            && self.virtual_viewport_uncovered())
        {
            self.commit_uncovered_virtual_scroll_cold(app);
        }
        let (snap_anim, snap_moved) = self.settle_scroll_snaps();
        animating |= source(growth_anim, AnimSource::GROWTH);
        animating |= source(scroll_anim || snap_anim, AnimSource::SCROLL);
        // A hold draws nothing while it waits: its wake asks for the one frame that ends it.
        let hold_wake = self.step_nudges();
        for stack in self.motion.stacks.values_mut() {
            stack.grown = 0.0;
        }
        let (mut reveals, reveal_finished) = self.motion.reveals_active(&self.scene);
        if reveal_finished { self.paint.spatial.pure_scroll_stamp = None; }
        if self.reveal_fps() <= 0.0 {
            animating |= source(reveals, AnimSource::REVEAL);
        }
        let mut read_followup = !self.commit.layout_seen.is_empty() && self.scroll_offset_changed_for_reads() && self.recommit_after_scroll_reads_cold(app, completions_queued, &mut sources, &mut waits, &mut animating);
        // Values set from `on_scroll_offset` show in the frame that scrolled.
        let dirty_before_tell = self.commit.dirty;
        let reads_held_before_tell = self.commit.record_view_reads && self.view_reads_unchanged();
        let told_scroll = self.tell_scroll_offsets(instant_scroll);
        let mut scroll_tell_followup = false;
        if told_scroll {
            let scroll_tell_dirtied = (!dirty_before_tell && self.commit.dirty)
                || (reads_held_before_tell && !self.view_reads_unchanged());
            let (ran_recommit, pending_dirty) = if scroll_tell_dirtied && self.layout_feedback_open() {
                (true, self.recommit_after_scroll_tell_cold(app, completions_queued, &mut sources, &mut waits, &mut animating))
            } else {
                self.sync_scroll_updates(app, completions_queued, &mut sources, &mut waits, &mut animating);
                (false, scroll_tell_dirtied)
            };
            if pending_dirty {
                let count = self.scroll.tell_followups & !SCROLL_TELL_PENDING;
                if count < SCROLL_TELL_CAP {
                    self.scroll.tell_followups = SCROLL_TELL_PENDING | (count + 1);
                    if ran_recommit || !dirty_before_tell {
                        self.commit.dirty = false;
                    }
                    scroll_tell_followup = true;
                }
            }
        }
        if !scroll_tell_followup && !self.scroll_tell_pending() { self.scroll.tell_followups = 0; }
        if told_scroll && !self.commit.layout_seen.is_empty() && self.scroll_reads_changed_after_tell_cold() { read_followup = true; }
        let materialized_scroll = self.materialize_eager_scroll_culls();
        let wrapped_text = self.wrap_presented_text();
        hooks::paint::record_moved_slice(&mut self.paint, self.scene.paint_changed());
        hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
        let filled_text = hooks::paint::fill_text(self);
        self.project_shape_links();
        if !reveals && self.motion.has_fading_reveals(&self.scene) {
            reveals = true;
            if self.reveal_fps() <= 0.0 { animating = true; sources |= AnimSource::REVEAL; }
        }
        let mut non_text_fill = animating;
        if filled_text {
            self.paint.spatial.pure_scroll_stamp = None;
            animating = true;
            sources |= AnimSource::TEXT_FILL;
        }
        if self.caret_blink_eligible() {
            self.edit
                .caret_blink
                .tick_if_due(self.clock, self.host.system_caret_blink);
        }
        let motion_clean_base = manual == 0.0
            && !exited
            && !completions_queued
            && !gate_flipped
            && !pruned
            && !live_size_ran
            && !self.frame.live_size_springs
            && waits.is_none()
            && !growth_anim
            && !scroll_anim
            && !scroll_clamped
            && !snap_anim
            && !snap_moved
            && hold_wake.is_none()
            && !reveals && !reveal_finished
            && !told_scroll
            && !self.has_pending_scroll_end()
            && !materialized_scroll
            && !filled_text
            && !wrapped_text
            && shadow_landed.is_empty();
        if self.tree.has_cache && hooks::paint::has_node_caches(&self.paint) {
            self.invalidate_resident_cache_idle_cold();
        }
        if let idle_paint::IdleBuildSkip::Skipped { animating } =
            self.try_skip_idle_build(motion_clean_base && !out_animating, motion_clean_base && out_animating)
        {
            return self.handle_idle_build_skip_wakes_cold(animating, hold_wake);
        }
        let scroll_moved = scroll_anim || scroll_clamped || snap_moved || told_scroll || instant_scroll || observer_snaps || self.scroll.scrolls.values().any(|st| st.frame_scroll_motion);
        let pre_obs_dirty = scroll_moved
            && self.sync_scroll_observers_before_build(app, completions_queued, observer_snaps, &mut sources, &mut waits, &mut animating);
        if !reveals && self.motion.has_fading_reveals(&self.scene) {
            reveals = true;
            if self.reveal_fps() <= 0.0 { animating = true; non_text_fill = true; sources |= AnimSource::REVEAL; }
        }
        if self.paint.repaint_pending { self.paint.spatial.pure_scroll_stamp = None; self.paint.repaint_pending = false; }
        self.paint.begin_frame();
        self.begin_exit_mask();
        let forced_off = hooks::paint::keep_off_once(&self.paint);
        self.motion.sync_live_anim_source((sources & AnimSource::LIVE) != 0);
        let prev_build_gen = self.tree.build_gen;
        let mut build_anim = hooks::paint::build(self);
        // Compensate drawn motion, leaving unrelated layout and growth springs alone.
        let mut chrome_projected = false;
        if !self.scroll.requests.is_empty() {
            self.follow_keeps_repaint_loop_cold(
                app, instant_scroll, forced_off, completions_queued,
                &mut sources, &mut waits, &mut animating, &mut build_anim, &mut chrome_projected,
            );
        }
        self.clear_finished_shut_holds();
        self.finish_keeps();
        self.paint.drawn_rect_wrote = self.write_drawn_rects();
        self.step_placeholder_clearance();
        let mut post_anim = build_anim | self.paint.drawn_rect_wrote | pre_obs_dirty | scroll_tell_followup | read_followup;
        // A selection's edge scroll stepped: it follows the pointer over this layout, and shows.
        let edge = self.laid_edge_scroll(app);
        if edge.repaint {
            self.edge_scroll_repaint_cold(
                app, instant_scroll, forced_off, completions_queued,
                &mut sources, &mut waits, &mut animating, &mut build_anim, &mut post_anim, &mut chrome_projected,
            );
        }
        post_anim |= edge.queued;
        let drag_edge_queued = self.laid_drag_edge_scroll();
        post_anim |= drag_edge_queued;
        let refresh_app_drag = !drag_edge_queued && crate::app_drag::is_globally_active();
        let refresh_file_drag = !drag_edge_queued && self.dragging_files();
        if refresh_app_drag || refresh_file_drag {
            let frame_id = self.frame.last_outer_frame_id();
            if scroll_anim
                || scroll_clamped
                || snap_moved
                || (frame_id != 0 && self.scroll.scroll_motion_frame == frame_id)
            {
                if refresh_app_drag { post_anim |= self.refresh_app_drag_hover_after_scroll(); }
                if refresh_file_drag { post_anim |= self.refresh_file_drag_hover_after_scroll(); }
            }
        }
        self.laid_autoscroll();
        post_anim |= self.has_due_scroll_snap();
        self.report_at_bottom();
        self.report_near_top();
        post_anim |= self.report_scroll_snap();
        post_anim |= self.report_scroll_offset_tx(app);
        post_anim |= self.report_visible_rows();
        post_anim |= self.report_layout();
        let lock_changed = self.sync_pointer_lock();
        // A report waits for the next frame: draw one to deliver it.
        post_anim |= self.report_drawn() | self.report_visible() | lock_changed;
        animating |= post_anim;
        non_text_fill |= post_anim;
        self.end_exit_mask();
        let mut source = |on: bool, bit: u16| {
            if on {
                sources |= bit;
            }
            on
        };
        // A track that `build` itself started (such as a hover let go by landing layout) is in the
        // store now even though the tick ran before `build`: land hover tracks on a settled frame,
        // then fold anything still running into `sources` / `waits`.
        if self.settled && self.settle_hover_tracks() {
            build_anim = true;
            animating = true;
            non_text_fill = true;
            self.paint.repaint_pending = true;
        }
        if self.scene.store().running() {
            waits = self.scene.store().waiting_until();
            if waits.is_none() {
                animating |= source(true, AnimSource::TRACKS);
            }
        } else if build_anim {
            // `build` changed an interaction track immediately (e.g. `scene.set`) or queued work
            // after painting: the next frame must repaint instead of taking a loop-only step.
            self.paint.note_cycle_other_deadline();
        }
        self.motion
            .record_rewind_tree(self.clock, self.viewport, &self.tree, &self.paint);
        let mut other_anim = animating || reveals;
        animating |= source(self.motion.loops_active(), AnimSource::LOOP);
        let scale_settling = source(self.paint.scale_settling(), AnimSource::SCALE_SETTLE);
        let videos_active = source(self.paint.videos_active(), AnimSource::VIDEO);
        animating |= scale_settling | videos_active;
        other_anim |= scale_settling | videos_active;
        animating |= source(self.paint.animated_icons(), AnimSource::ICON_ANIM);
        let shader_clocks = source(self.paint.shader_clocks_active(), AnimSource::SHADER_CLOCK);
        let caret_pulsing = source(self.edit.caret_blink.is_pulsing(), AnimSource::CARET_PULSE);
        animating |= shader_clocks | caret_pulsing;
        other_anim |= shader_clocks | caret_pulsing;
        let had_flights = self.ensure_released_text_for_flights();
        let before_flights_len = self.instances.len();
        let flights_active = hooks::paint::draw_text_flights(
            &mut self.paint,
            self.motion.flights_mut(),
            &self.tree,
            self.tree.geom(&self.commit.layout),
            &self.scene,
            &mut self.text,
            &mut self.images,
            &mut self.instances,
            self.env.scale,
            self.t,
            self.reduced_motion,
            self.viewport,
        );
        if had_flights || flights_active || self.instances.len() != before_flights_len {
            hooks::paint::invalidate_upload_prefix(&mut self.paint);
        }
        let flights_source = source(flights_active, AnimSource::TEXT_FLIGHT);
        // A launch that lands fast still leaves its input's placeholder fading back in.
        let placeholder_fading = source(
            self.motion
                .launches()
                .placeholder_fading(self.t, self.reduced_motion),
            AnimSource::TEXT_FLIGHT,
        );
        let text_fill_due = source(
            self.tree.text_fill_due(&self.paint.text_rows) || self.commit.eager_scroll_cull.has_incomplete_overscan(),
            AnimSource::TEXT_FILL,
        );
        animating |= flights_source | placeholder_fading | text_fill_due;
        other_anim |= flights_source | placeholder_fading | text_fill_due;
        if !animating && !hooks::paint::is_snapshot(&self.paint) && hooks::paint::raster_check_on() {
            hooks::paint::check_resting_raster(self);
        }
        if waits.is_some()
            || (!animating && !self.scroll.scrolls.is_empty())
            || (reveals && self.reveal_fps() > 0.0)
            || self.paint.icon_anim_wake().is_some()
            || hold_wake.is_some()
            || (self.pointer.hover_held() && self.tracks_hand_scroll_hover())
        {
            self.finish_motion_wakes_cold(
                waits, animating, reveals, hold_wake, &mut sources,
            );
        }
        self.note_atlas_miss_recovery();
        if self.tree.build_gen != prev_build_gen {
            self.images.end_frame();
        } else {
            self.images.end_overlay_frame();
        }
        if self.track_marks {
            self.marks.resize(self.instances.len(), 0);
        }
        self.commit.sync_scene_gauge(&self.scene);
        self.motion.set_anim_sources(sources);
        self.motion
            .set_non_text_fill_animating(non_text_fill || (sources & !AnimSource::TEXT_FILL) != 0);
        self.record_idle_paint_stamp(other_anim, animating, build_anim);
        if hooks::paint::step_retired_text(self, false) {
            sources |= AnimSource::TEXT_FILL;
            animating = true;
            self.motion.set_anim_sources(sources);
        }
        animating
    }

    /// Schedules one immediate recovery wake when a non-snapshot frame drops glyphs or icons from
    /// glyph atlas overflow (`Atlas::missed_this_frame`), without spinning if consecutive frames
    /// still exceed `MAX_OVERFLOW_PAGES`.
    #[doc(hidden)] pub fn note_atlas_miss_recovery(&mut self) {
        if hooks::paint::is_snapshot(&self.paint) {
            return;
        }
        let missed_now = self.text.atlas.missed_this_frame();
        if hooks::paint::note_atlas_miss_glyphs(&mut self.paint, missed_now) {
            self.schedule_wakes([std::time::Duration::ZERO]);
        }
    }

    /// Whether any scroll viewport has active coasting animation (`AnimSource::SCROLL`,
    /// `WheelEase`, `Momentum`, `Glide`, horizontal wheel/momentum/glide, or elastic edge-return)
    /// that will advance on the next display tick.
    #[cfg_attr(
        any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn has_active_scroll_coast(&self) -> bool {
        (self.motion.anim_sources() & AnimSource::SCROLL) != 0
            || self.scroll.scrolls.values().any(|st| {
                st.mode.wheel().is_some()
                    || st.glide().is_some()
                    || st.coast().abs() > 1.0
                    || st.x.coast().abs() > 1.0
                    || st.x.carried()
                    || st.coast_elastic[0]
                    || st.coast_elastic[1]
            })
    }

    /// Whether a pending or scheduled poll wake is already due at the current clock.
    #[inline]
    #[doc(hidden)] pub fn has_immediate_wake_pending(&self) -> bool {
        self.frame
            .pending
            .has_immediate_wake_at(self.clock, self.frame.wall_now_ns(self.clock))
            || self
                .frame
                .next_wake_deadline(self.clock)
                .is_some_and(|t| t <= self.clock)
    }

    /// Latches any `Live<T>`, `LiveShape`, `Pixels`, or live-size publication that arrived while a
    /// `Gate::QuietTimer` frame waited in `acquire()` after `step_quiet()`, repainting at
    /// `dt = 0.0` without re-running `poll()`. Reconciles `pixel_aspect_changed()` first so a
    /// resized image-dependent picture relayouts before this frame paints.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn latch_post_acquire_live(&mut self, app: &mut dyn AppDriver) -> bool {
        if !self.live_pending() {
            return false;
        }
        let live_woke = !self.text.async_fallbacks_ready() && self.take_live_wake();
        let mut aspect_snaps = false;
        if self.tree.has_pixel_aspect && self.pixel_aspect_changed() {
            self.commit.relayout = true;
            let mut tx = Tx {
                relayout: true,
                ..Tx::default()
            };
            self.commit
                .set_state_unchanged(!self.commit.dirty && !self.scroll_tell_pending() && self.commit.commits > 0);
            self.capture_flights_from_tx(&mut tx);
            self.capture_highlight_read_anchors(&mut tx);
            self.capture_keeps(&mut tx);
            tx.unprompted = self.motion.motion_needs_cause();
            if tx.unprompted {
                tx.commit = tx.commit.without_input();
            }
            aspect_snaps = tx.commit.snaps();
            self.commit_for(app, &tx, CommitWhy::RELAYOUT);
            self.apply_keeps(app);
            self.restore_reflow_caret(app, None);
        }
        let live_pending = live_woke || self.live_pending();
        let live_animating = self.latch_live(live_pending);
        let live_size = self.apply_live_sizes(app);
        if live_size.needs_virtual_commit {
            self.commit_virtual_scroll(app, &Tx::default());
        }
        if live_size.relaid_out { self.restore_reflow_caret(app, None); }
        let can_reuse = hooks::paint::invalidate_idle_and_can_reuse_keep_same_frame(&mut self.paint);
        if can_reuse {
            hooks::paint::advance_keep_frame(&mut self.paint);
        }
        let prev_non_text_fill = self.motion.non_text_fill_animating();
        self.motion.set_live_latched(live_animating);
        let motion_anim = self.step_motion(app, 0.0, aspect_snaps, self.commit.commits == 0 || aspect_snaps);
        self.motion.set_live_latched(false);
        let extra = live_animating || live_size.layout_reads_moved;
        self.motion
            .or_non_text_fill_animating(prev_non_text_fill || extra);
        if live_animating {
            self.motion.add_anim_sources(AnimSource::LIVE);
        }
        let scroll_tell_pending = self.scroll_tell_pending();
        let animating = ((motion_anim || extra) && self.time_scale > 0.0)
            || self.text.has_retired_paragraphs()
            || scroll_tell_pending;
        self.animating |= animating;
        animating
    }

    /// Subtree (preorder) paint order, then each flying element's subtree on top. A sticky
    /// element paints after its normal siblings (and before overlay siblings), so it covers the
    /// rows it's stuck over.
    #[inline(never)]
    #[doc(hidden)] pub fn update_layer_paint_order(&mut self) {
        let Self {
            paint,
            tree,
            commit,
            motion,
            scroll,
            scene,
            ..
        } = self;
        let key_index = tree.key_index_at(commit.commit_gen());
        paint.update_layer_paint_order(
            tree,
            key_index,
            &motion.flying,
            |id| motion.launches().launched(id),
            |i| {
                (scroll.requests.has_keeps()
                    && scroll.requests.keeps().any(|k| {
                        k.hold
                            .as_ref()
                            .is_some_and(|h| h.path == tree.node(i).path)
                    }))
                    || tree.node(i)
                        .sticky
                        .as_deref()
                        .is_some_and(crate::el::Sticky::has_edge)
            },
            |i| {
                !scene.exiting().is_empty()
                    && std::iter::successors(Some(i), |&p| tree.node(p).parent()).any(|p| {
                        scene_access::is_exiting_phase_at(scene, p, tree.node(p).id)
                    })
            },
        );
    }
}
