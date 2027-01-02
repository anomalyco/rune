//! One runtime frame, from queued input and polling to the final paint.

use super::*;
use crate::frame::stage::{FrameStage, StageGuard};

#[doc(hidden)] pub mod cold;

#[inline]
fn stage_if(on: bool, stage: FrameStage) -> StageGuard {
    if on { StageGuard::enter(stage) } else { StageGuard::default() }
}

/// Applies inline scroll-tell commit semantics (`Commit::instant` and `preserve_scroll_slack`)
/// only when `tx` carries a pure deferred scroll-tell follow-up with no other dirty work or
/// explicit motion request. Returns whether `tx` was updated.
#[inline]
pub(super) fn apply_pure_deferred_scroll_tell(tx: &mut Tx, scroll_tell: bool, other: bool) -> bool {
    if scroll_tell && !other && !tx.asked_motion && tx.motion.is_none() && tx.color_motion.is_none() {
        tx.commit = tx.commit.instant();
        tx.preserve_scroll_slack = true;
        true
    } else {
        false
    }
}

impl RuntimeCore {
    /// `elapsed` advances the logical clock when no wall clock drives it; `catch_up` steps
    /// running motion before the commit and `dt` steps all motion after it.
    #[doc(hidden)] pub fn frame_step(
        &mut self,
        app: &mut dyn AppDriver,
        elapsed: f64,
        mut catch_up: f64,
        mut dt: f64,
    ) -> bool {
        // Each queued action runs with its own input's arrival time; nothing else has one.
        let _input = crate::input::time::scope(None);
        self.frame.frame_seq = self.frame.frame_seq.wrapping_add(1);
        self.commit.panic.clear_caught_in_frame();
        self.interaction_frame_begins();
        let mut live_woke = self.take_live_wake();
        // Another window may have switched the font families since this one's last frame.
        self.follow_font_families();
        // Sync live page URL in case a programmatic `web::push_url` / `replace_url` ran reentrantly.
        self.sync_live_page_url();
        hooks::virtual_frame_begins(&mut self.commit.virtuals);
        self.frame.cache_counts = crate::FrameCacheCounts::default();
        let (memo_hits0, memo_misses0) = self.commit.memo_counts();
        self.paint.reset_keep_frame_counts();
        hooks::paint::begin_frame_telemetry(&mut self.paint, crate::frame::stage::obs_active());
        #[cfg(feature = "hot")]
        if self.frame.hot_changed() {
            self.apply_hot_reload_in_frame_cold(app);
        }
        let mut tx = std::mem::take(&mut self.frame.pending);
        let mut ran = false;
        let mut ran_shared = false;
        let mut why = if tx.polled_change && self.commit.dirty {
            CommitWhy::POLL
        } else {
            0
        };
        let commits0 = self.commit.commits;
        let retained_splices0 = self.commit.retained.stats.splices;
        let view_commits0 = self.commit.view_commits();
        let shaped0 = self.text.shaped;
        self.settled = false;
        self.motion.clear_landing_holds();
        self.motion.landed.begin_frame();
        // `RUNE_LOOP_CHECK=1`: the frame that runs instead of a checked step samples at its clock
        // and animation time so the two compare one instant.
        let check_t = self.paint.take_cycle_check_t();
        self.clock = self
            .paint
            .take_cycle_check_clock()
            .unwrap_or_else(|| self.wall_clock().unwrap_or(self.clock + elapsed));
        tx.clock = self.clock;
        if let Some(target_t) = check_t
            && self.time_scale > 0.0
        {
            catch_up = 0.0;
            dt = (target_t - self.t).max(0.0) / f64::from(self.time_scale);
        }
        if self.wall_start.is_none() {
            #[cfg(feature = "media")]
            crate::runtime::host_hooks::media_headless_frame(self.clock);
            live_woke |= self.take_live_wake();
        }
        if let Some((deadline, animation_time)) = self.motion.loop_wake()
            && !self.animating
        {
            self.apply_loop_wake_catchup_cold(deadline, animation_time, check_t.is_none(), catch_up, dt);
        }
        // Bring old tracks, growth and scroll to this frame's time before a poll or update
        // retargets them. Presenting waits for `step_motion`, so the frame is sampled and
        // built once.
        {
            let _motion = StageGuard::enter(FrameStage::Motion);
            if catch_up > 0.0 {
                self.catch_up_motion(catch_up);
            }
            self.step_keyboard_inset(catch_up + dt);
            if let Some(target_t) = check_t {
                self.motion.keep_loops_on_checked_clock(self.clock, target_t, self.time_scale, dt);
            } else {
                self.motion
                    .keep_loops_on_clock(&self.scene, self.t, self.clock, self.time_scale, dt);
            }
        }
        // Defer flushing a buffered half-sample while raw `on_touch` events are queued so a
        // same-timestamp partner behind an interleaved contact in FIFO order pairs before evaluation.
        let deferred_touch_hold = self.has_queued_raw_touch();
        if !deferred_touch_hold {
            self.flush_two_finger_touch();
        }
        let (polled, due) = self.frame.begin_frame_poll(self.clock);
        let due_touch = self
            .pointer
            .touch_hold_deadline()
            .is_some_and(|d| d <= self.clock)
            || self
                .pointer
                .touch_press_delay_deadline()
                .is_some_and(|d| d <= self.clock)
            || self.pointer.mouse_long_press_deadline().is_some_and(|d| d <= self.clock)
            || self.kbd.armed_space.long_press_deadline().is_some_and(|d| d <= self.clock);
        let due_arena = self
            .pointer
            .gesture_arena_deadline()
            .is_some_and(|d| d <= self.clock);
        let due_help = self.pointer.help_wait_due(self.clock);
        let due_repeat = self.pointer.press_repeat_due(self.clock);
        let due_keymap = self.kbd.keymap.pending_due(self.clock);
        let due_paste = self.edit.paste_queue.pending_due(self.clock);
        let due_web_wheel = self.scroll.web_wheel_phase.due(self.clock);
        self.frame.idle_frame_begins(
            self.animating,
            polled
                || due.any()
                || due_touch
                || due_arena
                || due_help
                || due_repeat
                || due_keymap
                || due_paste
                || due_web_wheel,
            live_woke,
        );
        if self.frame.drain_due_wakes(due) {
            self.commit.dirty = true;
        }
        let any_input_timer = due_repeat
            || due_arena
            || due_touch
            || due_keymap
            || due_paste
            || due_web_wheel
            || self.pointer.hover_delays.waiting()
            || self.edit.selectable.edge.running()
            || self.scroll.drag_edge.active()
            || self.pointer.autoscroll_active()
            || self.edit.spell_watch.is_some();
        let spell_marked = if any_input_timer {
            self.fire_frame_input_timers_cold(app, deferred_touch_hold)
        } else {
            false
        };
        self.frame.set_poll_capped(false);
        self.frame.visible_rows_followups = 0;
        self.commit.layout_seen.scroll_read_recommitted = false;
        let mut frame_had_input = self.frame.queue.has_input();
        let mut flush_read_deferred = self.commit.layout_seen.pending_unprompted_scroll_read
            && (frame_had_input || !self.frame.queue.is_empty() || app.has_poll())
            && self.flush_pending_unprompted_scroll_read_cold(app);
        if !polled && app.has_poll() {
            self.poll_frame_staged(app, &mut tx, frame_had_input, &mut ran, &mut ran_shared, &mut why);
        }
        if !polled && app.playground().is_some_and(|p| p.polls()) {
            self.poll_playground_staged(app, &mut tx, &mut ran, &mut ran_shared, &mut why);
        }
        if self.commit.commits == 0
            && self
                .frame
                .queue
                .iter()
                .any(|a| matches!(a, Action::WindowFocus(_)))
        {
            self.commit(app, &Tx::default());
        }
        let mut ran_layout = false;
        if !self.commit.virtuals.is_empty() {
            let _commit = stage_if(self.commit.commits != commits0, FrameStage::Commit);
            self.report_visible_rows();
        }
        // Hosts take a drag-out inside the move that asked for it; by now nothing will.
        self.drop_drag_out_request();
        self.sync_remote_app_drag();
        let mut input_stage = stage_if(
            !self.frame.queue.is_empty()
                || !self.pointer.drag_ends.borrow().is_empty()
                || !self.pointer.drag_actions.borrow().is_empty()
                || deferred_touch_hold
                || tx.cold().is_some_and(|c| c.cancel_pointer || c.handoff_drag_out.is_some() || c.start_drag_out.is_some())
                || (hooks::selection_registered()
                    && self.edit.selection_basis_changed(self.commit.commits)),
            FrameStage::Input,
        );
        self.enqueue_drag_actions();
        let ended: Vec<_> = self.pointer.drag_ends.borrow_mut().drain(..).collect();
        let queue = if self.frame.queue.is_empty() && ended.is_empty() {
            ActionQueue::default()
        } else {
            order_drag_ends(self.take_action_queue(), ended, &mut self.pointer.drags_open)
        };
        let mut queue = self.hold_files(queue, ran || self.commit.dirty || self.scroll_tell_pending());
        // Something besides a checked live-only event wants this frame's commit, so a change
        // it makes isn't the live-only handler's.
        #[cfg(debug_assertions)]
        let mut ran_other = ran;
        let mut handler_ran = false;
        let cancel_seq = self.pointer.cancel_pointer_seq;
        let mut drag_cancelled = self.flush_cancel_pointer(
            app,
            &mut tx,
            &mut ran,
            &mut ran_shared,
            &mut why,
            &mut handler_ran,
            #[cfg(debug_assertions)]
            &mut ran_other,
        );
        if self.pointer.cancel_pointer_seq != cancel_seq {
            let mut unended = self.pointer.cancelled_gesture_owners.take();
            queue.retain_mut(|a| match a {
                Action::Gesture(chain, g) => g.retain_after_cancel(chain, unended.as_deref_mut()),
                _ => true,
            });
        }
        // A host settle (an uncover, a restore, a shown window) lands the tree the frame began
        // with, before this frame's input runs. The input's own commit below then animates, so
        // a dialog the first press closes still plays its exit.
        if self.commit.is_settling() && queue.has_input() {
            self.settle_before_input(app, &mut tx, &mut why);
            ran = false;
            #[cfg(debug_assertions)]
            {
                ran_other = false;
            }
        }
        let mut pointer_hover = false;
        self.run_action_queue(
            app,
            queue,
            &mut tx,
            &mut ran,
            &mut ran_shared,
            &mut ran_layout,
            &mut why,
            &mut pointer_hover,
            &mut handler_ran,
            &mut drag_cancelled,
            #[cfg(debug_assertions)]
            &mut ran_other,
        );
        if deferred_touch_hold || self.pointer.touch.state.has_pending_two_finger_move() {
            self.flush_two_finger_touch();
            self.run_deferred_touch_hold_cold(
                app, &mut tx, &mut ran, &mut ran_shared, &mut ran_layout, &mut why,
                &mut pointer_hover, &mut handler_ran, &mut drag_cancelled,
                #[cfg(debug_assertions)] &mut ran_other,
            );
        }
        // Once a frame, however often a drag moved the selection, and in time for this commit.
        let sel_changes = self.selection_changes(app);
        if !sel_changes.is_empty() {
            self.run_selection_changes_cold(
                app, sel_changes, &mut tx, &mut ran, &mut ran_shared, &mut why, &mut handler_ran,
                #[cfg(debug_assertions)] &mut ran_other,
            );
        }
        input_stage.end();
        let cold_follow = |t: &Tx| t.cold().is_some_and(|c| !c.keys.is_empty() || !c.dispatch_actions.is_empty() || !c.scoped_pointers.is_empty() || c.keymap_op.is_some() || c.cancel_pending_key_sequence);
        if app.has_poll() || cold_follow(&tx) {
            self.poll_follow_ups_staged(
                app,
                &mut tx,
                &mut ran,
                &mut ran_shared,
                &mut ran_layout,
                &mut why,
                &mut pointer_hover,
                &mut handler_ran,
                &mut frame_had_input,
                #[cfg(debug_assertions)]
                &mut ran_other,
            );
        }
        let mut end_of_frame = EndOfFrameRequests::take_from(&mut tx);
        self.latch_requests(app, &mut tx);
        // A handler asked for a menu: the hover it takes ends in this commit, not a frame later.
        // An open in-window fallback menu takes clicks on its items, so it keeps the pointer.
        if !self.host.popup_fallback.is_active() && !self.host.popups.is_empty() {
            self.release_pointer_for_popup_cold(
                app, &mut tx, &mut end_of_frame, &mut ran, &mut ran_shared, &mut ran_layout,
                &mut why, &mut pointer_hover, &mut frame_had_input,
                #[cfg(debug_assertions)] &mut ran_other,
            );
        }
        self.release_files();
        self.schedule_tx_wakes(&mut tx);
        if self.edit.caret_watch && self.caret_moved(None) {
            self.commit.dirty = true;
        }
        if hooks::paint::app_drag_view_dirty(self) {
            self.commit.dirty = true;
        }
        let (pending_unprompted_read, read_moved) = if flush_read_deferred {
            (false, false)
        } else {
            (std::mem::take(&mut self.commit.layout_seen.pending_unprompted_scroll_read), self.layout_reads_moved())
        };
        self.commit.set_read_moved(read_moved);
        if self.tree.has_pixel_aspect && self.pixel_aspect_changed() {
            self.commit.relayout = true;
        }
        let settling = self.commit.is_settling();
        let has_scroll_request = tx.scroll_asked() || self.edit.caret_follow;
        let retained_dirty = self.commit.retained.prune_and_has_live();
        let scroll_tell_deferred = self.scroll_tell_pending();
        let shifted = !(self.commit.dirty || scroll_tell_deferred || self.commit.relayout || settling)
            && self.virtual_window_changed();
        // When a scroll request is about to move viewports and nothing else needs a commit,
        // wait for the request so we remount once at the new offset instead of filling the old one.
        let defer_shift = shifted
            && !ran
            && !ran_layout
            && !read_moved
            && !tx.commit.lands()
            && has_scroll_request;
        if ran_shared {
            app.notify_state_changed();
        }
        self.scroll.tell_followups &= !super::motion::SCROLL_TELL_PENDING;
        let besides = self.commit.dirty
            || self.commit.relayout
            || settling
            || retained_dirty
            || (shifted && !defer_shift);
        let other = ran || besides;
        if other {
            self.scroll.tell_followups = 0;
        }
        self.count_layout_echo(
            ran_layout || read_moved || (scroll_tell_deferred && !other),
            other,
        );
        if other || ran_layout || read_moved || scroll_tell_deferred {
            if self.commit.relayout && !ran && !self.commit.dirty && !scroll_tell_deferred {
                if self.commit.is_viewport_stepped() {
                    tx.window_step = true
                } else {
                    tx.relayout = true
                }
            }
            match self.commit.pending_settle() {
                commit::PendingSettle::PinBottom => tx.commit = Commit::Settle,
                commit::PendingSettle::KeepScroll => {
                    tx.commit = tx.commit.merge(Commit::SettleKeepScroll)
                }
                commit::PendingSettle::None => {}
            }
            apply_pure_deferred_scroll_tell(&mut tx, scroll_tell_deferred, other);
            self.settled = tx.commit.lands();
            let state_unchanged = !ran
                && !self.commit.dirty
                && !self.commit.state_dirty
                && !scroll_tell_deferred
                && !ran_layout
                && !settling
                && self.commit.commits > 0;
            self.commit.set_state_unchanged(state_unchanged);
            #[cfg(debug_assertions)]
            if ran_other || besides || ran_layout || read_moved || scroll_tell_deferred {
                self.frame.clear_live_check();
            }
            {
                let _motion = StageGuard::enter(FrameStage::Motion);
                self.capture_flights_from_tx(&mut tx);
                self.capture_highlight_read_anchors(&mut tx);
                let retained_scope = state_unchanged
                    && !self.commit.relayout
                    && !self.commit.reuse.read_moved
                    && !shifted
                    && retained_dirty
                    && tx.cold().is_none_or(|c| c.scroll_releases.is_empty() && c.scroll_holds.is_empty())
                    && self.retained_global_blocker(&tx).is_none();
                self.capture_keeps_scoped(&mut tx, retained_scope);
            }
            let flag = |on: bool, bit: u16| if on { bit } else { 0 };
            // Motion has a cause: the user, in this window. A commit nothing in this frame's
            // input asked for shows what it brings in its final state (`Tx::unprompted`).
            tx.unprompted = !tx.asked_motion
                && (flush_read_deferred
                    || ((self.motion.motion_needs_cause()
                        || (pending_unprompted_read && read_moved))
                        && why & CommitWhy::INPUT == 0));
            // Its layout lands too, as an instant change's does: a container that grows to fit what a
            // server brought doesn't ease to its height (motion already running keeps on).
            if tx.unprompted {
                tx.commit = tx.commit.without_input();
            }
            #[cfg(debug_assertions)]
            if self.checking_live_only() && self.sync_live_sizes_for_check(app) {
                let snap = self.view_print();
                if let Some((_, before)) = self.frame.live_check.as_mut() {
                    *before = snap;
                }
            }
            self.commit_for(
                app,
                &tx,
                why | flag(self.commit.dirty || scroll_tell_deferred, CommitWhy::DIRTY)
                    | flag(self.commit.relayout, CommitWhy::RELAYOUT)
                    | flag(settling, CommitWhy::SETTLE)
                    | flag(retained_dirty, CommitWhy::RETAINED)
                    | flag(shifted, CommitWhy::VIRTUAL)
                    | flag(ran_layout, CommitWhy::LAYOUT)
                    | flag(read_moved, CommitWhy::READ),
            );
            #[cfg(debug_assertions)]
            {
                let check = self.frame.take_live_check();
                self.compare_live_check(check);
            }
            {
                let _motion = StageGuard::enter(FrameStage::Motion);
                self.apply_keeps(app);
            }
            if flush_read_deferred && !self.layout_reads_moved_peek() { self.commit.layout_seen.pending_unprompted_scroll_read = false; flush_read_deferred = false; }
        }
        self.kbd.pending_nav_key = false;
        self.finish_deferred_field_menu(app, &mut tx, Some(&mut end_of_frame));
        self.finish_deferred_popup_menu(app, &mut tx, Some(&mut end_of_frame));
        #[cfg(debug_assertions)]
        {
            self.frame.clear_live_check();
        }
        let mut post_commit_stage = stage_if(self.commit.commits != commits0, FrameStage::Commit);
        let (mount_rounds, mount_shared) = self.deliver_mounts(
            app,
            &mut tx,
            commits0,
            &mut end_of_frame,
            mount::MAX_MOUNT_ROUNDS,
        );
        if mount_shared {
            app.notify_state_changed();
        }
        if std::mem::take(&mut tx.request_poll) {
            self.schedule_wakes([std::time::Duration::ZERO]);
        }
        if let Some(cold) = tx.cold.as_deref_mut() {
            cold.keep_on_screen.clear();
        }
        self.queue_reveal_selected(&mut tx, pointer_hover);
        #[cfg(debug_assertions)]
        let instant_scroll = tx.cold().and_then(|cold| {
            cold.scroll_offsets
                .iter()
                .find(|r| tx.commit.snaps() || r.glide.is_none())
                .map(|r| r.key.clone())
        });
        self.edit.caret_follow_check = None;
        let follow = std::mem::take(&mut self.edit.caret_follow);
        let commits_before_scroll = self.commit.commits;
        self.finish_scroll_requests(app, &mut tx, follow);
        if self.edit.selectable.pending_move.is_seeking() {
            self.drive_pending_caret(app);
        }
        #[cfg(target_os = "linux")]
        {
            self.note_primary_selection(app);
            self.serve_primary(app);
        }
        if defer_shift
            && self.commit.commits == commits_before_scroll
            && self.virtual_window_changed()
        {
            self.commit_virtual_scroll(app, &Tx::default());
        }
        // Those scrolls moved the caret or field selection after the commit a view placed from it saw.
        if (self.edit.caret_watch && self.caret_moved(None)) || self.field_selection_read_moved() {
            self.commit(
                app,
                &Tx {
                    commit: Commit::Instant,
                    preserve_scroll_slack: true,
                    ..Tx::default()
                },
            );
        }
        self.deliver_visible_rows(app, &tx, commits0, pointer_hover);
        if self.commit.commits != commits_before_scroll && mount_rounds < mount::MAX_MOUNT_ROUNDS {
            let (late_rounds, late_shared) = self.deliver_mounts(
                app,
                &mut tx,
                commits0,
                &mut end_of_frame,
                mount::MAX_MOUNT_ROUNDS - mount_rounds,
            );
            if late_shared {
                app.notify_state_changed();
            }
            if late_rounds > 0 {
                let late_follow = std::mem::take(&mut self.edit.caret_follow);
                self.finish_scroll_requests(app, &mut tx, late_follow);
            }
        }
        #[cfg(debug_assertions)]
        {
            let scrolling = self.scrolling();
            self.commit
                .watch_frame(view_commits0, scrolling, instant_scroll.as_deref());
        }
        if tx.cold().is_some_and(|c| c.select.is_some()) {
            self.apply_tx_select_cold(app, &mut tx);
        }
        // What the commit or a `Tx::select_text` changed is heard next frame.
        let changes = self.selection_changes(app);
        self.frame.queue.extend(changes);
        let interaction_changed = if self.needs_frame_interaction() {
            self.update_interaction(None)
        } else {
            self.land_carried_interaction();
            false
        };
        post_commit_stage.end();
        #[cfg(any(test, feature = "test-helpers"))]
        if let Some(publish) = MID_FRAME.with(|hook| hook.borrow_mut().take()) {
            publish();
        }
        // Poll and input can publish after the initial wake read without committing. When no
        // picture sizes itself from its image (`has_pixel_aspect`), take the wake before latching
        // so this frame draws the published value without asking for a second, identical frame;
        // any publication after the take still wakes the next frame. With `has_pixel_aspect`,
        // retain the wake so a picture whose size changed after `pixel_aspect_changed` still gets
        // next frame's layout.
        if !self.tree.has_pixel_aspect && !self.text.async_fallbacks_ready() {
            live_woke |= self.take_live_wake();
        }
        let dt = if self.fit_frame_holds() { 0.0 } else { dt };
        let live_pending = live_woke || self.live_pending();
        let live_animating = self.latch_live_with_lead(live_pending, dt * f64::from(self.time_scale));
        let live_mutated = self.frame.last_latch_mutated;
        let live_size = {
            let _layout = stage_if(
                !self.frame.live_size_patches.is_empty() || !self.frame.live_text_reflows.is_empty(),
                FrameStage::Layout,
            );
            self.apply_live_sizes(app)
        };
        if live_size.needs_virtual_commit {
            self.commit_virtual_scroll(app, &Tx::default());
        }
        if live_size.relaid_out { self.restore_reflow_caret(app, None); }
        if tx.cold().is_some_and(|c| c.trace.is_some()) {
            self.emit_tx_trace_cold(&mut tx);
        }
        let committed = self.commit.commits != commits0;
        hooks::paint::sync_app_drag_preview(self, app, committed);
        let instant_scroll = tx.commit.snaps() || self.settled;
        let base_no_commit = !ran
            && !handler_ran
            && !interaction_changed
            && !drag_cancelled
            && !ran_layout
            && !read_moved
            && !spell_marked
            && !live_size.relaid_out
            && !live_size.layout_reads_moved
            && !self.settled
            && self.commit.commits == commits0;
        let frame_no_commit = base_no_commit && !live_animating;
        let frame_quiet = frame_no_commit && !live_mutated && !self.live_pending();
        let frame_pixels_candidate = frame_no_commit && !live_mutated;
        let frame_active_shape_candidate = frame_no_commit
            && !frame_had_input
            && !live_mutated
            && !self.needs_commit()
            && !self.commit.relayout
            && !self.text.async_fallbacks_ready();
        let direct_live_base = frame_no_commit
            && !frame_had_input
            && live_mutated
            && !self.live_pending()
            && !self.needs_commit()
            && !self.commit.relayout
            && !self.text.async_fallbacks_ready()
            && !self.frame.live_size_springs
            && self.frame.live_size_patches.is_empty()
            && self.frame.live_text_reflows.is_empty();
        self.frame.frame_direct_fill_candidate = direct_live_base
            && self.frame.last_latch_only_direct_fills && !self.frame.last_latch_direct_fills.is_empty();
        self.frame.live.text_latch.candidate = direct_live_base
            && self.frame.live.text_latch.only && !self.frame.live.text_latch.nodes.is_empty();
        self.frame.frame_quiet_track_live_candidate = base_no_commit
            && (live_animating || live_mutated)
            && self.frame.last_latch_only_quiet_tracks
            && !self.frame.live.waker().visible_pending()
            && !self.tree.has_live_pixels
            && !self.tree.has_pixel_aspect
            && !self.frame.live_size_springs
            && self.frame.live_size_patches.is_empty()
            && self.frame.live_text_reflows.is_empty();
        hooks::paint::set_frame_candidates(
            &mut self.paint,
            frame_quiet,
            frame_pixels_candidate,
            frame_active_shape_candidate,
        );
        self.motion.set_live_latched(live_animating);
        let mut animating = self.step_motion(app, dt, instant_scroll, commits0 == 0 || instant_scroll);
        let extra_anim =
            live_animating || live_size.layout_reads_moved || self.host.keyboard_inset_animating();
        animating |= extra_anim;
        let prev_non_text_fill = self.motion.non_text_fill_animating() || extra_anim;
        self.frame.frame_direct_fill_candidate = false;
        self.frame.last_latch_direct_fills.clear();
        self.frame.live.text_latch.clear();
        self.frame.frame_quiet_track_live_candidate = false;
        self.frame.last_latch_only_quiet_tracks = false;
        self.frame.last_latch_quiet_tracks.clear();
        hooks::paint::set_frame_candidates(&mut self.paint, false, false, false);
        if self.deliver_popup_menu_fallback_after_paint(app, &mut tx, Some(&mut end_of_frame)) {
            animating |= self.step_motion(app, 0.0, true, true);
        }
        self.motion.set_live_latched(false);
        self.motion.or_non_text_fill_animating(prev_non_text_fill);
        if tx.cold().is_some_and(|cold| !cold.highlight_reads.is_empty()) {
            let _motion = StageGuard::enter(FrameStage::Motion);
            self.run_post_layout_highlight_reads(app, &mut tx);
        }
        let rechecks = tx.take_cold(|cold| &mut cold.recheck_held_drag);
        if !rechecks.is_empty() {
            self.arm_recheck_held_drags(rechecks);
        }
        if self.text_epoch_behind() {
            self.commit.relayout = true;
        }
        self.stats.shaped = self.text.shaped - shaped0;
        let (memo_hits1, memo_misses1) = self.commit.memo_counts();
        let (paint_hits, paint_misses) = self.paint.keep_frame_counts();
        self.frame.cache_counts = crate::FrameCacheCounts::new(
            memo_hits1
                .saturating_sub(memo_hits0)
                .min(u64::from(u32::MAX)) as u32,
            memo_misses1
                .saturating_sub(memo_misses0)
                .min(u64::from(u32::MAX)) as u32,
            paint_hits,
            paint_misses,
        );
        let filling = self.virtual_filling();
        let retiring_text = self.text.has_retired_paragraphs();
        let scroll_tell_pending = self.scroll_tell_pending();
        if live_animating {
            self.motion.add_anim_sources(AnimSource::LIVE);
        }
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
        let flush_read_pending = flush_read_deferred && self.layout_feedback_open();
        if flush_read_deferred && !flush_read_pending { self.commit.layout_seen.pending_unprompted_scroll_read = false; }
        if scroll_tell_pending || flush_read_pending { self.motion.or_non_text_fill_animating(true); }
        self.animating = (animating && self.time_scale > 0.0)
            || filling
            || retiring_text
            || scroll_tell_pending
            || flush_read_pending;
        self.finish_keep_frame_telemetry(
            self.commit.commits != commits0,
            self.commit.retained.stats.splices != retained_splices0,
            self.commit.view_commits() != view_commits0,
            paint_hits,
            paint_misses,
        );
        #[cfg(debug_assertions)]
        if !hooks::paint::is_snapshot(&self.paint) {
            self.finish_idle_frame_debug_cold();
        }
        if crate::runtime::tooling_hooks::interaction_on() {
            let _commit = stage_if(self.commit.commits != commits0, FrameStage::Commit);
            self.interaction_built();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if app.has_shared_popup_sync() && (self.commit.commits != commits0 || self.shared_popup_needs_post_frame_sync()) { self.sync_shared_popups_after_commit_cold(app, &mut end_of_frame); }
        self.fulfill_headless_subtree_captures();
        if !end_of_frame.is_empty() {
            self.deliver_end_of_frame_requests_cold(end_of_frame);
        }
        // `finish_paint_frame` clears deferred skips when paint completes; clear any survivor here
        // when paint was skipped (idle frame) or stubbed so skips never leak across frames.
        if self.scroll.scoped_anchors_skipped {
            self.scroll.clear_scoped_anchor_skips();
        }
        self.pointer.hover_hold_frame_ends();
        self.animating
    }

    /// Detaches `self.frame.queue` for draining while leaving it empty and swapping in any
    /// recycled backing buffer so steady frames reuse `ActionQueue` capacity.
    #[inline]
    #[doc(hidden)] pub fn take_action_queue(&mut self) -> ActionQueue {
        if self.frame.queue.is_empty() {
            return ActionQueue::default();
        }
        let spare = ACTION_QUEUE_SPARE.try_with(std::cell::Cell::take).unwrap_or_default();
        std::mem::replace(&mut self.frame.queue, ActionQueue::from_empty_vec(spare))
    }

    #[inline]
    #[doc(hidden)] pub fn recycle_action_queue(&mut self, queue: ActionQueue) {
        if queue.capacity() > 0 {
            self.recycle_action_vec(queue.into_vec());
        }
    }

    #[inline]
    #[doc(hidden)] pub fn recycle_action_deque(&mut self, mut deque: std::collections::VecDeque<Queued>) {
        deque.clear();
        if deque.capacity() > 0 {
            self.recycle_action_vec(Vec::from(deque));
        }
    }

    pub(crate) fn recycle_action_vec(&mut self, mut buf: Vec<Queued>) {
        buf.clear();
        if buf.capacity() == 0 {
            return;
        }
        if buf.capacity() > ACTION_QUEUE_MAX_RETAINED {
            buf.shrink_to(ACTION_QUEUE_MAX_RETAINED);
        }
        if self.frame.queue.is_empty() && self.frame.queue.capacity() < buf.capacity() {
            buf = std::mem::replace(&mut self.frame.queue, ActionQueue::from_empty_vec(buf)).into_vec();
        }
        if buf.capacity() == 0 {
            return;
        }
        if let Ok(false) = ACTION_QUEUE_HOOKS_REGISTERED.try_with(|c| c.replace(true)) {
            crate::runtime::rest::register_thread_rest_hook(clear_action_queue_spare);
            crate::runtime::rest::register_thread_trim_hook(trim_action_queue_spare);
        }
        ACTION_QUEUE_SPARE.try_with(|cell| {
            let prev = cell.take();
            cell.set(if buf.capacity() > prev.capacity() { buf } else { prev });
        }).ok();
    }
}

const ACTION_QUEUE_MAX_RETAINED: usize = 64;

rune_core::tls::thread_local! {
    static ACTION_QUEUE_SPARE: std::cell::Cell<Vec<Queued>> = const { std::cell::Cell::new(Vec::new()) };
    static ACTION_QUEUE_HOOKS_REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn clear_action_queue_spare() {
    ACTION_QUEUE_SPARE.try_with(|c| c.set(Vec::new())).ok();
}

fn trim_action_queue_spare() {
    ACTION_QUEUE_SPARE.try_with(|c| {
        let mut buf = c.take();
        if buf.capacity() > ACTION_QUEUE_MAX_RETAINED {
            buf.shrink_to(ACTION_QUEUE_MAX_RETAINED);
        }
        c.set(buf);
    }).ok();
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    /// Runs once inside the next frame, after layout and just before live values latch: a
    /// publication from another thread landing at the worst moment.
    #[doc(hidden)]
    pub static MID_FRAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}
