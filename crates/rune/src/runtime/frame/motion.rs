//! Per-frame motion stepping, delayed-motion wakes, loop visibility and layer paint order.
use super::*;

impl RuntimeCore {
    /// Effective reduced-motion flag from the last commit (seeded from
    /// [`Self::set_system_reduced_motion`] and optionally overridden by [`Cx::reduced_motion`]).
    #[inline]
    pub fn reduced_motion(&self) -> bool {
        self.reduced_motion
    }

    /// Effective animation time scale from the last commit (`1.0` by default, configured via
    /// [`Cx::time_scale`] in `0.0..=8.0`).
    #[inline]
    pub fn time_scale(&self) -> f32 {
        self.time_scale
    }

    /// frame-profile: the paths of drawn nodes whose loop is running, which wake the window.
    #[cfg(feature = "frame-profile")]
    pub(crate) fn fp_loops(&self) -> Vec<String> {
        self.tree
            .nodes
            .iter()
            .enumerate()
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
    pub(crate) fn loops_shown(&self) -> bool {
        (!self.reduced_motion && self.paint.animated_icons_shown())
            || self.paint.shader_clocks_active()
            || self.edit.caret_blink.is_pulsing()
            || self.tree.nodes.iter().enumerate().any(|(i, n)| {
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
    pub(in crate::runtime) fn wake_for_icon_anim(&mut self, at: f64) {
        if !self.frame.live.visible() || self.time_scale <= 0.0 {
            return;
        }
        let wake = self.clock + (at - self.t).max(0.0) / self.time_scale as f64;
        self.motion.arm_loop_wake(wake, at);
    }

    /// Wakes for a discrete hard-blink caret toggle at logical clock `due` without marking
    /// `cycles.mixed`, so quiet loop frames and `loop_step` continue running while `clock < due`
    /// and decline to an ordinary frame once `due` arrives.
    pub(in crate::runtime) fn wake_for_caret_blink(&mut self, due: f64) {
        if !self.frame.live.visible() || self.time_scale <= 0.0 {
            return;
        }
        let at = self.t + (due - self.clock).max(0.0) * self.time_scale as f64;
        self.motion.arm_loop_wake(due, at);
    }

    /// Wakes for the next frame of a tooltip fade on the independent runtime clock `due`, even
    /// when `time_scale == 0.0`, without inserting an unkeyed poll timer into `frame.wake_deadlines`.
    pub(in crate::runtime) fn wake_for_tooltip_fade(&mut self, due: f64) {
        self.paint.note_cycle_other_deadline();
        if !self.frame.live.visible() {
            return;
        }
        let at = self.t + (due - self.clock).max(0.0) * self.time_scale.max(0.0) as f64;
        self.motion.arm_loop_wake(due, at);
    }

    /// Earliest pending post-`PoseOnly` overlay scrollbar fade-out deadline (`hold_until > now`)
    /// across all mounted `scroll_chrome` drivers (`None` when none are waiting).
    pub(in crate::runtime) fn earliest_chrome_hold_wake_at(&mut self, now: f64) -> Option<f64> {
        let commit_gen = self.commit.commit_gen();
        let kept = if self.tree.fresh_node_lists(commit_gen).is_none() {
            Some(self.node_lists())
        } else {
            None
        };
        let lists = kept
            .as_deref()
            .or_else(|| self.tree.fresh_node_lists(commit_gen))?;
        lists
            .on_scroll_offset
            .iter()
            .filter_map(|&i| {
                self.tree
                    .nodes
                    .get(i)?
                    .cold
                    .get()?
                    .rare
                    .get()?
                    .scroll_chrome
                    .as_ref()?
                    .post_pose_hold_wake_at(now)
            })
            .min_by(f64::total_cmp)
    }

    /// Arms or slides the dedicated scroll hover/nudge hold wake (`scroll_hold_wake`) without
    /// disturbing unrelated caret-blink, ambient-loop, or animated-image wakes.
    pub(in crate::runtime) fn wake_for_scroll_hold(&mut self, due: Option<f64>) {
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

    pub(in crate::runtime) fn catch_up_motion(&mut self, dt: f64) {
        let step = dt * self.time_scale as f64;
        self.t += step;
        self.scene.set_time(self.t);
        self.motion.add_caught_up(step as f32);
        self.step_growth(step as f32);
        self.step_scroll_by(step as f32, true);
    }

    fn finish_live_size_in_motion(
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

    pub(in crate::runtime) fn sync_scroll_updates(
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

    pub(in crate::runtime) fn step_motion(
        &mut self,
        app: &mut dyn AppDriver,
        dt: f64,
        instant_scroll: bool,
        observer_snaps: bool,
    ) -> bool {
        let _motion_stage =
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Motion);
        self.land_carried_interaction();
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
            for node in &self.tree.nodes {
                self.scene.trace_name(node.id, node.trace_name);
                self.scene.trace_namespace(node.id, node.trace_namespace);
            }
        }
        self.motion.step_loops_into_scene(
            &self.tree.nodes,
            &self.tree.node_index,
            &mut self.scene,
            self.reduced_motion,
        );
        self.end_unseen_exits();
        let out = self.scene.frame();
        let (out_animating, exited) = (out.animating, !out.exited.is_empty());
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
        land_group_fades(&mut self.scene, &mut self.tree.nodes, &self.tree.node_index);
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
            self.update_layer_paint_order();
            if self
                .tree
                .fresh_input_indices()
                .is_none_or(|ix| !ix.modal_nodes.is_empty())
            {
                self.refresh_modal_index();
            }
        }
        if gate_flipped {
            let took = self.take_live_wake();
            if self.latch_live(took) {
                sources |= AnimSource::LIVE;
                animating = true;
                waits = None;
            }
            let gate_size = self.apply_live_sizes(app);
            self.finish_live_size_in_motion(app, gate_size, &mut animating, &mut sources);
            self.scene.present();
        }
        let mut source = |on: bool, bit: u16| {
            if on {
                sources |= bit;
            }
            on
        };
        let growth_anim = self.step_growth(step as f32);
        let mut scroll_anim = self.step_scroll(step as f32);
        self.settle_stick_bottom_stops(app);
        scroll_anim |= self.step_glide_reveal(app);
        if (growth_anim || scroll_anim)
            && !self.commit.virtuals.is_empty()
            && self.virtual_viewport_uncovered()
        {
            self.commit_virtual_scroll(app, &Tx::default());
            self.scene.present();
            self.commit.sync_scene_gauge(&self.scene);
        }
        let (snap_anim, snap_moved) = self.settle_scroll_snaps();
        animating |= source(growth_anim, AnimSource::GROWTH);
        animating |= source(scroll_anim || snap_anim, AnimSource::SCROLL);
        // A hold draws nothing while it waits: its wake asks for the one frame that ends it.
        let hold_wake = self.step_nudges();
        for stack in self.motion.stacks.values_mut() {
            stack.grown = 0.0;
        }
        let reveals = self.motion.reveals_active(&self.scene);
        if self.reveal_fps() <= 0.0 {
            animating |= source(reveals, AnimSource::REVEAL);
        }
        // Values set from `on_scroll_offset` show in the frame that scrolled.
        let told_scroll = self.tell_scroll_offsets(instant_scroll);
        if told_scroll {
            self.sync_scroll_updates(
                app,
                completions_queued,
                &mut sources,
                &mut waits,
                &mut animating,
            );
        }
        let materialized_scroll = self.materialize_eager_scroll_culls();
        let wrapped_text = self.wrap_presented_text();
        self.paint
            .record_moved(self.scene.paint_changed().iter().copied());
        let filled_text = self.fill_text();
        self.project_shape_links();
        let mut non_text_fill = animating;
        if filled_text {
            animating = true;
            sources |= AnimSource::TEXT_FILL;
        }
        if self.caret_blink_eligible() {
            self.edit
                .caret_blink
                .tick_if_due(self.clock, self.host.system_caret_blink);
        }
        let motion_clean = manual == 0.0
            && !out_animating
            && !exited
            && !completions_queued
            && !gate_flipped
            && !pruned
            && !live_size_ran
            && !self.frame.live_size_springs
            && waits.is_none()
            && !growth_anim
            && !scroll_anim
            && !snap_anim
            && !snap_moved
            && hold_wake.is_none()
            && !reveals
            && !told_scroll
            && !materialized_scroll
            && !filled_text
            && !wrapped_text
            && shadow_landed.is_empty();
        let chrome_hold_wake = self.earliest_chrome_hold_wake_at(self.now_clock().max(self.clock));
        if self.tree.has_cache
            && self.paint.node_caches.iter().any(|(id, c)| {
                c.awaiting_elision
                    && self.text.atlas.resident_caches.get(&id.0) == Some(&c.signature)
            })
        {
            self.paint.fast.clear_idle_stamp();
        }
        if let idle_paint::IdleBuildSkip::Skipped { animating } =
            self.try_skip_idle_build(motion_clean)
        {
            self.motion.set_non_text_fill_animating(animating);
            let phased_hold_wake = (self.pointer.hover_held() && self.tracks_hand_scroll_hover())
                .then(|| self.scroll.wheel_phased_hover_hold_due(self.clock))
                .flatten();
            let scroll_hold_wake = [hold_wake, phased_hold_wake, chrome_hold_wake]
                .into_iter()
                .flatten()
                .min_by(f64::total_cmp);
            if scroll_hold_wake.is_some() {
                self.wake_for_scroll_hold(scroll_hold_wake);
            }
            self.commit.sync_scene_gauge(&self.scene);
            return animating;
        }
        let scroll_moved = scroll_anim || snap_moved || told_scroll || instant_scroll || observer_snaps || self.scroll.scrolls.values().any(|st| st.frame_scroll_motion);
        let pre_obs_dirty = scroll_moved
            && self.sync_scroll_observers_before_build(app, completions_queued, observer_snaps, &mut sources, &mut waits, &mut animating);
        self.paint.begin_frame();
        self.begin_exit_mask();
        let forced_off = self.paint.keep_off_once();
        let mut build_anim = self.build();
        // Compensate drawn motion, leaving unrelated layout and growth springs alone.
        let mut chrome_projected = false;
        for _ in 0..3 {
            if !self.follow_keeps() {
                break;
            }
            if self.project_kept_chrome(instant_scroll) {
                chrome_projected = true;
                self.sync_scroll_updates(
                    app,
                    completions_queued,
                    &mut sources,
                    &mut waits,
                    &mut animating,
                );
                self.paint
                    .record_moved(self.scene.paint_changed().iter().copied());
            }
            // Preserve `PaintKeep` reuse across same-frame scroll compensation when the frame was
            // not forced fresh (`off_once`) and the prior pass did not mutate interaction tracks or
            // land unseen virtual entrances. Without advancing `keep.frame`, `keep_begin` sees
            // `second == true` and drops `PaintKeep` (`k.on = false`), forcing a full-tree repaint.
            if !forced_off && self.paint.fast.can_reuse_keep_same_frame() {
                self.paint.advance_keep_frame();
            }
            build_anim |= self.build();
        }
        self.clear_finished_shut_holds();
        self.finish_keeps();
        self.paint.drawn_rect_wrote = self.write_drawn_rects();
        self.step_placeholder_clearance();
        let mut post_anim = build_anim | self.paint.drawn_rect_wrote | pre_obs_dirty;
        // A selection's edge scroll stepped: it follows the pointer over this layout, and shows.
        let edge = self.laid_edge_scroll(app);
        if edge.repaint {
            if self.tell_scroll_offsets(instant_scroll) {
                chrome_projected = true;
                self.sync_scroll_updates(
                    app,
                    completions_queued,
                    &mut sources,
                    &mut waits,
                    &mut animating,
                );
                self.paint
                    .record_moved(self.scene.paint_changed().iter().copied());
            }
            if !forced_off && self.paint.fast.can_reuse_keep_same_frame() {
                self.paint.advance_keep_frame();
            }
            let repaint_anim = self.build();
            build_anim |= repaint_anim;
            post_anim |= repaint_anim;
        }
        post_anim |= edge.queued;
        post_anim |= self.laid_drag_edge_scroll();
        self.laid_autoscroll();
        post_anim |= self.has_due_scroll_snap();
        self.report_at_bottom();
        self.report_near_top();
        post_anim |= self.report_scroll_snap();
        post_anim |= self.report_visible_rows();
        self.report_layout();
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
        // store now even though the tick ran before `build`: fold it into `sources` / `waits` so
        // traces, `reveal_fps`, and `loop_step` see it before the next frame.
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
            .record_rewind(self.clock, self.viewport, &self.tree.nodes, &self.paint);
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
        let had_flights = !self.motion.flights().is_empty();
        let before_flights_len = self.instances.len();
        let flights_active = self.paint.draw_text_flights(
            self.motion.flights_mut(),
            &self.tree.nodes,
            &self.tree.tables,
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
            self.paint.fast.invalidate_upload_prefix();
        }
        let flights_source = source(flights_active, AnimSource::TEXT_FLIGHT);
        // A launch that lands fast still leaves its input's placeholder fading back in.
        let placeholder_fading = source(
            self.motion
                .launches()
                .placeholder_fading(self.t, self.reduced_motion),
            AnimSource::TEXT_FLIGHT,
        );
        let text_fill_due = source(self.text_fill_due(), AnimSource::TEXT_FILL);
        animating |= flights_source | placeholder_fading | text_fill_due;
        other_anim |= flights_source | placeholder_fading | text_fill_due;
        if !animating && !self.paint.is_snapshot() && raster_check::on() {
            self.check_resting_raster();
        }
        if let Some(at) = waits {
            self.wake_for_motion(at);
        }
        if !animating && let Some(at) = self.slack_hold_wake_at() {
            self.wake_for_motion(at);
        }
        if reveals && self.reveal_fps() > 0.0 {
            if animating {
                sources |= AnimSource::REVEAL;
            } else {
                self.wake_for_motion(
                    self.t + (1.0 / f64::from(self.reveal_fps())) * f64::from(self.time_scale),
                );
            }
        }
        if let Some(at) = self.paint.icon_anim_wake() {
            self.wake_for_icon_anim(at);
        }
        // An instant scroll's hold draws nothing until it ends: wake for the one frame that
        // resolves hover then, taken from the state each frame so a re-arm moves it on.
        let chrome_hold_wake = if !told_scroll && !chrome_projected {
            chrome_hold_wake
        } else {
            self.earliest_chrome_hold_wake_at(self.now_clock().max(self.clock))
        };
        let phased_hold_wake = (self.pointer.hover_held() && self.tracks_hand_scroll_hover())
            .then(|| self.scroll.wheel_phased_hover_hold_due(self.clock))
            .flatten();
        let scroll_hold_wake = [hold_wake, phased_hold_wake, chrome_hold_wake]
            .into_iter()
            .flatten()
            .min_by(f64::total_cmp);
        if scroll_hold_wake.is_some() {
            self.wake_for_scroll_hold(scroll_hold_wake);
        }
        self.note_atlas_miss_recovery();
        self.images.end_frame();
        if self.track_marks {
            self.marks.resize(self.instances.len(), 0);
        }
        self.commit.sync_scene_gauge(&self.scene);
        self.motion.set_anim_sources(sources);
        self.motion
            .set_non_text_fill_animating(non_text_fill || (sources & !AnimSource::TEXT_FILL) != 0);
        self.record_idle_paint_stamp(other_anim, animating, build_anim);
        animating
    }

    /// Schedules one immediate recovery wake when a non-snapshot frame drops glyphs or icons from
    /// glyph atlas overflow (`Atlas::missed_this_frame`), without spinning if consecutive frames
    /// still exceed `MAX_OVERFLOW_PAGES`.
    pub(in crate::runtime) fn note_atlas_miss_recovery(&mut self) {
        if self.paint.is_snapshot() {
            return;
        }
        let missed_now = self.text.atlas.missed_this_frame();
        if missed_now && !self.paint.fast.prev_frame_missed_glyphs {
            self.schedule_wakes([std::time::Duration::ZERO]);
        }
        self.paint.fast.prev_frame_missed_glyphs = missed_now;
    }

    /// Whether any scroll viewport has active coasting animation (`AnimSource::SCROLL`,
    /// `WheelEase`, `Momentum`, `Glide`, horizontal wheel/momentum/glide, or elastic edge-return)
    /// that will advance on the next display tick.
    #[cfg_attr(
        any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
        allow(dead_code)
    )]
    #[inline]
    pub(crate) fn has_active_scroll_coast(&self) -> bool {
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
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn has_immediate_wake_pending(&self) -> bool {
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
    pub(crate) fn latch_post_acquire_live(&mut self, app: &mut dyn AppDriver) -> bool {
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
                .set_state_unchanged(!self.commit.dirty && self.commit.commits > 0);
            let tracing = self.tracing();
            self.motion.capture_flights(
                &self.tree,
                &mut self.paint,
                &mut self.text,
                self.env.scale,
                self.viewport,
                self.t,
                tracing,
                &mut tx,
            );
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
        self.paint.fast.invalidate_idle();
        if self.paint.fast.can_reuse_keep_same_frame() {
            self.paint.advance_keep_frame();
        }
        let prev_non_text_fill = self.motion.non_text_fill_animating();
        let motion_anim = self.step_motion(app, 0.0, aspect_snaps, self.commit.commits == 0 || aspect_snaps);
        let retained_anim = self.paint.has_presenter() && self.step_retained_present_after_motion();
        let extra = live_animating || live_size.layout_reads_moved || retained_anim;
        self.motion
            .or_non_text_fill_animating(prev_non_text_fill || extra);
        if live_animating {
            self.motion.add_anim_sources(AnimSource::LIVE);
        }
        let animating = (motion_anim || extra) && self.time_scale > 0.0;
        self.animating |= animating;
        animating
    }

    /// Subtree (preorder) paint order, then each flying element's subtree on top. A sticky
    /// element paints after its normal siblings (and before overlay siblings), so it covers the
    /// rows it's stuck over.
    #[inline]
    pub(in crate::runtime) fn update_layer_paint_order(&mut self) {
        let Self {
            paint,
            tree,
            commit,
            motion,
            scroll,
            scene,
            ..
        } = self;
        let key_index = tree.key_index_for(&tree.nodes, commit.commit_gen());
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
                            .is_some_and(|h| h.path == tree.nodes[i].path)
                    }))
                    || tree.nodes[i]
                        .sticky
                        .as_deref()
                        .is_some_and(crate::el::Sticky::has_edge)
            },
            |i| {
                !scene.exiting().is_empty()
                    && std::iter::successors(Some(i), |&p| tree.nodes[p].parent()).any(|p| {
                        matches!(
                            scene.phase(tree.nodes[p].id),
                            Some(PresencePhase::Exiting { .. })
                        )
                    })
            },
        );
    }
}
