//! Outlined cold helpers for `RuntimeCore::frame_step`.
//!
//! Keeps rare frame-step branches (hot reload, idle loop-wake catchup, input timers, deferred
//! touch holds, selection-change dispatch, popup pointer release, `Tx::select_text`, `Tx::trace`,
//! debug idle-frame checking, and end-of-frame host requests) out of line so `frame_step` compiles
//! quickly on WebAssembly.

use super::*;
use crate::frame::stage::{FrameStage, StageGuard};

impl RuntimeCore {
    #[cfg(feature = "hot")]
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn apply_hot_reload_in_frame_cold(&mut self, app: &mut dyn AppDriver) {
        #[cfg(not(target_arch = "wasm32"))]
        let restart_required =
            app.poll_hot_slot_in_frame() == crate::runtime::driver::HotSlotPoll::RestartRequired;
        #[cfg(target_arch = "wasm32")]
        let restart_required = false;
        if !restart_required {
            if app.has_hot_setup() {
                // Re-run `setup` through the patch table so theme, font, and state setup
                // edits take effect before the patched view commits.
                let ((), setup) = crate::with_scene_setup(|| {
                    crate::text::lend(&mut self.text, || app.run_hot_setup())
                });
                self.frame.merge_scene_setup(setup);
                self.follow_font_families();
            }
            // Replace handler trait objects before queued input can call an old vtable.
            // A regular commit preserves keyed nodes, scrolls and spring velocities.
            self.commit.clear_memo(&mut self.tree, &mut self.scene);
            self.commit(app, &Tx::default());
        }
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn apply_loop_wake_catchup_cold(
        &mut self,
        deadline: f64,
        animation_time: f64,
        check_t_is_none: bool,
        catch_up: f64,
        dt: f64,
    ) {
        if check_t_is_none {
            // Native shells cap dt after idle. Advance the sleeping part of the
            // delay before new handlers retarget, without double-stepping manual time.
            let elapsed =
                animation_time - (deadline - self.clock).max(0.0) * self.time_scale as f64;
            self.t += (elapsed - self.t - (catch_up + dt) * self.time_scale as f64).max(0.0);
            self.scene.set_time(self.t);
        }
        if self.clock >= deadline {
            self.motion.clear_loop_wake();
        }
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn fire_frame_input_timers_cold(
        &mut self,
        app: &mut dyn AppDriver,
        deferred_touch_hold: bool,
    ) -> bool {
        let _input_timers = StageGuard::enter(FrameStage::Input);
        self.fire_hover_delays();
        self.fire_press_repeat();
        self.fire_edge_scroll();
        self.fire_drag_edge_scroll();
        self.fire_autoscroll();
        self.fire_gesture_arena_clock(app);
        if !deferred_touch_hold {
            self.fire_touch_press_delay();
            self.fire_touch_hold(app);
        }
        self.fire_mouse_long_press();
        self.fire_key_long_press();
        self.fire_keymap_timeout();
        self.fire_paste_timeout();
        self.fire_web_wheel_phase_timeout();
        let (wake, spell_marked) =
            hooks::spell_pause_tick(&mut self.edit.spell_watch, self.clock);
        if let Some(at) = wake
            && let Some(delay) = Tx::wake_delay(at, self.clock)
        {
            self.schedule_wakes([delay]);
        }
        spell_marked
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn run_deferred_touch_hold_cold(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        ran: &mut bool,
        ran_shared: &mut bool,
        ran_layout: &mut bool,
        why: &mut u16,
        pointer_hover: &mut bool,
        handler_ran: &mut bool,
        drag_cancelled: &mut bool,
        #[cfg(debug_assertions)] ran_other: &mut bool,
    ) {
        self.fire_touch_press_delay();
        self.fire_touch_hold(app);
        if !self.frame.queue.is_empty() {
            let hold_queue = self.take_action_queue();
            self.run_action_queue(
                app,
                hold_queue,
                tx,
                ran,
                ran_shared,
                ran_layout,
                why,
                pointer_hover,
                handler_ran,
                drag_cancelled,
                #[cfg(debug_assertions)]
                ran_other,
            );
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn run_selection_changes_cold(
        &mut self,
        app: &mut dyn AppDriver,
        changes: Vec<Action>,
        tx: &mut Tx,
        ran: &mut bool,
        ran_shared: &mut bool,
        why: &mut u16,
        handler_ran: &mut bool,
        #[cfg(debug_assertions)] ran_other: &mut bool,
    ) {
        for action in changes {
            #[cfg(debug_assertions)]
            let checks = self.frame.live_checks();
            let res = self.run_action(app, action, None, None, tx);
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
                *why |= CommitWhy::DIRTY;
            }
            self.flush_cancel_pointer(
                app,
                tx,
                ran,
                ran_shared,
                why,
                handler_ran,
                #[cfg(debug_assertions)]
                ran_other,
            );
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn release_pointer_for_popup_cold(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        end_of_frame: &mut EndOfFrameRequests,
        ran: &mut bool,
        ran_shared: &mut bool,
        ran_layout: &mut bool,
        why: &mut u16,
        pointer_hover: &mut bool,
        frame_had_input: &mut bool,
        #[cfg(debug_assertions)] ran_other: &mut bool,
    ) {
        let mut popup_input = StageGuard::enter(FrameStage::Input);
        if self.release_pointer_for_popup() {
            let mut popup_handler_ran = false;
            let mut taken = self.take_action_queue().into_vec();
            for queued in taken.drain(..) {
                if !matches!(
                    queued.action,
                    Action::HoverChange(..)
                        | Action::PressingChange(..)
                        | Action::LinkHover(..)
                        | Action::TextHoverOffset(..)
                ) {
                    self.frame.queue.push_queued(queued);
                    continue;
                }
                #[cfg(debug_assertions)]
                let checks = self.frame.live_checks();
                let res = self.run_action(
                    app,
                    queued.action,
                    queued.press_activation,
                    queued.mods_snapshot,
                    tx,
                );
                #[cfg(debug_assertions)]
                let non_live = res.ran && checks == self.frame.live_checks();
                #[cfg(not(debug_assertions))]
                let non_live = res.ran;
                #[cfg(debug_assertions)]
                {
                    *ran_other |= non_live;
                }
                popup_handler_ran |= non_live;
                *ran_shared |= res.shared;
                if res.ran {
                    *ran = true;
                    *why |= if queued.input { CommitWhy::INPUT } else { CommitWhy::DIRTY };
                }
            }
            self.recycle_action_vec(taken);
            popup_input.end();
            let cold_follow = tx.cold().is_some_and(|c| {
                !c.keys.is_empty()
                    || !c.dispatch_actions.is_empty()
                    || !c.scoped_pointers.is_empty()
                    || c.keymap_op.is_some()
                    || c.cancel_pending_key_sequence
            });
            if !self.frame.poll_capped()
                && ((app.has_poll() && (popup_handler_ran || tx.request_poll)) || cold_follow)
            {
                self.poll_follow_ups_staged(
                    app,
                    tx,
                    ran,
                    ran_shared,
                    ran_layout,
                    why,
                    pointer_hover,
                    &mut popup_handler_ran,
                    frame_had_input,
                    #[cfg(debug_assertions)]
                    ran_other,
                );
            }
            end_of_frame.extend_from(tx);
            self.latch_requests(app, tx);
        }
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn apply_tx_select_cold(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) {
        if let Some(request) = tx.take_cold(|cold| &mut cold.select) {
            let from_change = tx.take_cold(|cold| &mut cold.select_from_change);
            self.edit.selectable.unfroze_dirty = false;
            self.apply_select_request(app, request, from_change);
            if self.take_unfroze_dirty() {
                self.commit_for(
                    app,
                    &Tx {
                        preserve_scroll_slack: true,
                        ..Tx::default()
                    },
                    CommitWhy::DIRTY,
                );
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn emit_tx_trace_cold(&mut self, tx: &mut Tx) {
        if let Some(trace) = tx.take_cold(|cold| &mut cold.trace) {
            for event in trace.events {
                self.trace_event(event);
            }
            for (name, kind, value) in trace.channels {
                self.trace_channel(name, kind, value);
            }
        }
    }

    #[cfg(debug_assertions)]
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn finish_idle_frame_debug_cold(&mut self) {
        let clear = self.clear_color();
        let opaque = !self.surfaces.is_empty()
            || !self.paint.materials().is_empty()
            || self.paint.videos_active()
            || self.paint.animated_icons()
            || self.paint.shader_clocks_active();
        let title = self.host.window_title.current();
        self.frame.idle_frame_ends(
            self.clock,
            self.animating,
            clear,
            self.viewport,
            self.env.scale,
            self.paint.srgb_blend(),
            self.transparent,
            self.images.copies,
            &self.instances,
            opaque,
            title,
        );
        self.check_scroll_spill_warnings_cold();
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    #[doc(hidden)] pub fn deliver_end_of_frame_requests_cold(&mut self, mut end_of_frame: EndOfFrameRequests) {
        #[cfg(not(target_arch = "wasm32"))]
        self.capture_shared_popup_end_of_frame(&mut end_of_frame);
        if !end_of_frame.open_urls.is_empty() {
            self.open_urls(end_of_frame.open_urls);
        }
        if !end_of_frame.open_paths.is_empty() {
            self.open_paths(end_of_frame.open_paths);
        }
        if !end_of_frame.open_with_paths.is_empty() {
            self.open_paths_with(end_of_frame.open_with_paths);
        }
        if !end_of_frame.trash_paths.is_empty() {
            self.trash_paths(end_of_frame.trash_paths);
        }
        if !end_of_frame.quick_look_paths.is_empty() {
            self.quick_look_paths(end_of_frame.quick_look_paths);
        }
        if !end_of_frame.look_ups.is_empty() {
            self.queue_look_ups(end_of_frame.look_ups);
        }
        if !end_of_frame.haptics.is_empty() {
            let now = self.clock;
            self.host.haptics.push_at(end_of_frame.haptics, now);
        }
    }

    /// Flushes a pending scroll-triggered layout-read swap (from a `PoseOnly` rejection or a
    /// deferred post-clamp / timer-substep follow-up) as unprompted `CommitWhy::READ` commit(s)
    /// before `poll` or queued input handlers mutate app state on the new frame. Loops up to
    /// `MAX_CLAMP_FLUSH` times while `apply_keeps` / `step_scroll(0.0)` clamps across another
    /// threshold, reopening `Feedback::Quiet` at most once per outer frame and recording
    /// `scroll_read_recommitted_frame`. Returns `true` when the cap is hit with a pending read
    /// still moved so `frame_step` leaves it deferred to the next outer frame.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn flush_pending_unprompted_scroll_read_cold(
        &mut self,
        app: &mut dyn AppDriver,
    ) -> bool {
        // Strictly below `layout_read::ECHOES` (4) so a fresh flush defers before tripping `Quiet`.
        const MAX_CLAMP_FLUSH: usize = 3;
        self.commit.layout_seen.pending_unprompted_scroll_read = false;
        let frame_id = self.frame.last_outer_frame_id();
        let can_reopen = if frame_id != 0 {
            self.commit.layout_seen.scroll_read_recommitted_frame != Some(frame_id)
        } else {
            !self.commit.layout_seen.scroll_read_recommitted
        };
        let mut flushed = false;
        let mut still_pending = false;
        for _ in 0..MAX_CLAMP_FLUSH {
            let moved = if !flushed && can_reopen {
                self.layout_reads_moved()
            } else {
                self.layout_feedback_open() && self.layout_moved(None, None, false)
            };
            if !moved {
                break;
            }
            if !flushed {
                flushed = true;
                if frame_id != 0 {
                    self.commit.layout_seen.scroll_read_recommitted_frame = Some(frame_id);
                } else {
                    self.commit.layout_seen.scroll_read_recommitted = true;
                }
            }
            self.count_layout_echo(true, false);
            let follow_tx = Tx {
                commit: if self.settled {
                    crate::el::Commit::SettleKeepScroll
                } else {
                    crate::el::Commit::Unprompted
                },
                unprompted: true,
                preserve_scroll_slack: true,
                ..Tx::default()
            };
            let state_unchanged = !self.commit.dirty
                && !self.commit.state_dirty
                && !self.commit.relayout
                && !self.scroll_tell_pending()
                && self.commit.commits > 0;
            self.commit.dirty = false;
            self.commit.set_read_moved(true);
            self.commit.set_state_unchanged(state_unchanged);
            self.commit_for(app, &follow_tx, crate::runtime::CommitWhy::READ);
            {
                let _motion = StageGuard::enter(FrameStage::Motion);
                self.apply_keeps(app);
                self.step_scroll(0.0);
            }
            let clamped = std::mem::take(&mut self.scroll.clamp_pending);
            if clamped && !self.commit.virtuals.is_empty() && self.virtual_viewport_uncovered() {
                self.commit_uncovered_virtual_scroll_cold(app);
            }
            self.scene.present();
            hooks::paint::record_moved_slice(&mut self.paint, self.scene.paint_changed());
            hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
            self.commit.sync_scene_gauge(&self.scene);
            still_pending = (clamped || self.scroll_offset_changed_for_reads())
                && self.layout_reads_moved_peek();
            if !still_pending {
                break;
            }
        }
        if still_pending {
            self.commit.layout_seen.pending_unprompted_scroll_read = true;
        }
        still_pending
    }

    /// Runs any attached shared-state `PopupHost` sync before the app's own `poll` so popup
    /// handlers mutate `S` and enqueue notifications before the parent window inspects them.
    #[inline]
    pub(crate) fn invoke_poll_with_shared_popups(
        &mut self,
        app: &mut dyn AppDriver,
        clock: f64,
        one: &mut Tx,
    ) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let popup_changed = self.run_shared_popup_sync(app, one);
        #[cfg(target_arch = "wasm32")]
        let popup_changed = false;
        let user_changed = app.poll(clock, one);
        popup_changed || user_changed
    }

    /// Propagates a parent window commit or focus change to any open shared-state popups in the
    /// same frame so changes made by window handlers redraw open popups without waiting for
    /// another wake.
    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    pub(super) fn sync_shared_popups_after_commit_cold(
        &mut self,
        app: &mut dyn AppDriver,
        end_of_frame: &mut EndOfFrameRequests,
    ) {
        let mut one = self.transaction(app);
        let changed = self.run_shared_popup_sync(app, &mut one);
        if one.cold().is_some() {
            end_of_frame.extend_from(&mut one);
            self.latch_after_picks(app, &mut one);
        }
        if !one.wakes.is_empty() || one.cold().is_some() {
            crate::runtime::input::action::queue::merge(&mut self.frame.pending, one);
        }
        if changed {
            self.commit.dirty = true;
            self.commit.note_state_mutated();
            app.notify_state_changed();
            self.frame.pending.wakes.push(std::time::Duration::ZERO);
        }
    }

    /// Re-samples already-running motion and repaints after a slow pre-acquire frame step during
    /// which an off-thread stall worker presented newer poses. Does not re-run `poll()`, queued
    /// handlers, or `view()`, and leaves interaction-frame tracking intact.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn resample_motion_after_stall(
        &mut self,
        app: &mut dyn AppDriver,
        catch_up: f64,
        dt: f64,
    ) -> bool {
        let total = catch_up + dt;
        self.clock = self.wall_clock().unwrap_or(self.clock + total);
        {
            let _motion = StageGuard::enter(FrameStage::Motion);
            if catch_up > 0.0 {
                self.catch_up_motion(catch_up);
            }
            self.step_keyboard_inset(total);
            self.motion
                .keep_loops_on_clock(&self.scene, self.t, self.clock, self.time_scale, dt);
        }
        let can_reuse = hooks::paint::invalidate_idle_and_can_reuse_keep_same_frame(&mut self.paint);
        if can_reuse {
            hooks::paint::advance_keep_frame(&mut self.paint);
        }
        let motion_anim = self.step_motion(app, dt, false, false);
        let extra = self.host.keyboard_inset_animating();
        let filling = self.virtual_filling();
        let retiring_text = self.text.has_retired_paragraphs();
        let scroll_tell_pending = self.scroll_tell_pending();
        if self.time_scale <= 0.0 {
            self.motion.set_anim_sources(0);
            self.motion.set_non_text_fill_animating(false);
        }
        if retiring_text {
            self.motion.add_anim_sources(AnimSource::TEXT_FILL);
        }
        if filling {
            self.motion.add_anim_sources(AnimSource::VIRTUAL_FILL);
            self.motion.or_non_text_fill_animating(true);
        }
        if scroll_tell_pending {
            self.motion.or_non_text_fill_animating(true);
        }
        let animating = ((motion_anim || extra) && self.time_scale > 0.0)
            || filling
            || retiring_text
            || scroll_tell_pending;
        self.animating = animating;
        animating
    }
}