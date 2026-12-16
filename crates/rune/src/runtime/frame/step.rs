//! One runtime frame, from queued input and polling to the final paint.

use super::*;
use crate::frame::stage::{FrameStage, StageGuard};

#[inline]
fn stage_if(on: bool, stage: FrameStage) -> StageGuard {
    if on { StageGuard::enter(stage) } else { StageGuard::default() }
}

impl RuntimeCore {
    /// `elapsed` advances the logical clock when no wall clock drives it; `catch_up` steps
    /// running motion before the commit and `dt` steps all motion after it.
    pub(in crate::runtime) fn frame_step(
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
        self.paint
            .keep
            .begin_frame_telemetry(crate::frame::stage::obs_active());
        #[cfg(feature = "hot")]
        if self.frame.hot_changed() {
            #[cfg(not(target_arch = "wasm32"))]
            let restart_required =
                app.poll_hot_slot_in_frame() == super::driver::HotSlotPoll::RestartRequired;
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
                self.commit.clear_memo();
                self.commit(app, &Tx::default());
            }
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
        #[cfg(debug_assertions)]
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
        if let Some(target_t) = check_t
            && self.time_scale > 0.0
        {
            catch_up = 0.0;
            dt = (target_t - self.t).max(0.0) / f64::from(self.time_scale);
        }
        if self.wall_start.is_none() {
            #[cfg(feature = "media")]
            {
                crate::video::headless_frame(self.clock);
                // Fake recorders publish this frame's level to bound meters, drawn this frame.
                crate::recorder::headless_frame(self.clock);
            }
            live_woke |= self.take_live_wake();
        }
        if let Some((deadline, animation_time)) = self.motion.loop_wake()
            && !self.animating
        {
            if check_t.is_none() {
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
        let (polled, due) = self.frame.begin_frame_poll(self.clock);
        let due_touch = self
            .pointer
            .touch_hold_deadline()
            .is_some_and(|d| d <= self.clock)
            || self
                .pointer
                .touch_press_delay_deadline()
                .is_some_and(|d| d <= self.clock)
            || self
                .pointer
                .mouse_long_press_deadline()
                .is_some_and(|d| d <= self.clock);
        let due_arena = self
            .pointer
            .gesture_arena_deadline()
            .is_some_and(|d| d <= self.clock);
        let due_help = self.pointer.help_wait_due(self.clock);
        let due_repeat = self.pointer.press_repeat_due(self.clock);
        let due_keymap = self.kbd.keymap.pending_due(self.clock);
        let due_paste = self.edit.paste_queue.pending_due(self.clock);
        self.frame.idle_frame_begins(
            self.animating,
            polled
                || due.any()
                || due_touch
                || due_arena
                || due_help
                || due_repeat
                || due_keymap
                || due_paste,
            live_woke,
        );
        if self.frame.drain_due_wakes(due) {
            self.commit.dirty = true;
        }
        let mut input_timers = stage_if(
            due_repeat || due_arena || due_touch || due_keymap || due_paste
                || self.pointer.hover_delays.waiting()
                || self.edit.selectable.edge.running()
                || self.scroll.drag_edge.active()
                || self.pointer.autoscroll_active()
                || self.edit.spell_watch.is_some(),
            FrameStage::Input,
        );
        self.fire_hover_delays();
        self.fire_press_repeat();
        self.fire_edge_scroll();
        self.fire_drag_edge_scroll();
        self.fire_autoscroll();
        self.fire_gesture_arena_clock(app);
        // Defer touch-hold firing until queued `on_touch` contacts resolve in `run_action_queue`
        // so a declined second finger cancels finger 1's pending hold instead of racing past it.
        let deferred_touch_hold = self.has_queued_raw_touch();
        if !deferred_touch_hold {
            self.fire_touch_press_delay();
            self.fire_touch_hold(app);
        }
        self.fire_mouse_long_press();
        self.fire_keymap_timeout();
        self.fire_paste_timeout();
        // Marks are paint's (`paint::content`), and this frame paints: a pause that ends or words
        // the checker brought back show without the view running again.
        let (wake, spell_marked) =
            hooks::spell_pause_tick(&mut self.edit.spell_watch, self.clock);
        if let Some(at) = wake
            && let Some(delay) = Tx::wake_delay(at, self.clock)
        {
            self.schedule_wakes([delay]);
        }
        input_timers.end();
        self.frame.set_poll_capped(false);
        let mut frame_had_input = self.frame.queue.has_input();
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
                || deferred_touch_hold
                || tx.cold().is_some_and(|c| c.cancel_pointer || c.handoff_drag_out.is_some())
                || self.edit.selection_basis_changed(self.commit.commits),
            FrameStage::Input,
        );
        let ended: Vec<_> = self.pointer.drag_ends.borrow_mut().drain(..).collect();
        let queue = order_drag_ends(
            std::mem::take(&mut self.frame.queue),
            ended,
            &mut self.pointer.drags_open,
        );
        let queue = self.hold_files(queue, ran || self.commit.dirty);
        // Something besides a checked live-only event wants this frame's commit, so a change
        // it makes isn't the live-only handler's.
        #[cfg(debug_assertions)]
        let mut ran_other = ran;
        let mut handler_ran = false;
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
        if deferred_touch_hold {
            self.fire_touch_press_delay();
            self.fire_touch_hold(app);
            if !self.frame.queue.is_empty() {
                let hold_queue = std::mem::take(&mut self.frame.queue);
                self.run_action_queue(
                    app,
                    hold_queue,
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
            }
        }
        // Once a frame, however often a drag moved the selection, and in time for this commit.
        for action in self.selection_changes(app) {
            #[cfg(debug_assertions)]
            let checks = self.frame.live_checks();
            let res = self.run_action(app, action, None, None, &mut tx);
            #[cfg(debug_assertions)]
            let non_live = res.ran && checks == self.frame.live_checks();
            #[cfg(not(debug_assertions))]
            let non_live = res.ran;
            #[cfg(debug_assertions)]
            {
                ran_other |= non_live;
            }
            handler_ran |= non_live;
            ran_shared |= res.shared;
            if res.ran {
                ran = true;
                why |= CommitWhy::DIRTY;
            }
            self.flush_cancel_pointer(
                app,
                &mut tx,
                &mut ran,
                &mut ran_shared,
                &mut why,
                &mut handler_ran,
                #[cfg(debug_assertions)]
                &mut ran_other,
            );
        }
        input_stage.end();
        let cold_follow = |t: &Tx| t.cold().is_some_and(|c| !c.keys.is_empty() || !c.dispatch_actions.is_empty() || c.keymap_op.is_some() || c.cancel_pending_key_sequence);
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
            let mut popup_input = StageGuard::enter(FrameStage::Input);
            if self.release_pointer_for_popup() {
                let mut popup_handler_ran = false;
                for queued in std::mem::take(&mut self.frame.queue) {
                    if !matches!(
                        queued.action,
                        Action::HoverChange(..) | Action::PressingChange(..) | Action::LinkHover(..) | Action::TextHoverOffset(..)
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
                        &mut tx,
                    );
                    #[cfg(debug_assertions)]
                    let non_live = res.ran && checks == self.frame.live_checks();
                    #[cfg(not(debug_assertions))]
                    let non_live = res.ran;
                    #[cfg(debug_assertions)]
                    {
                        ran_other |= non_live;
                    }
                    popup_handler_ran |= non_live;
                    ran_shared |= res.shared;
                    if res.ran {
                        ran = true;
                        why |= if queued.input { CommitWhy::INPUT } else { CommitWhy::DIRTY };
                    }
                }
                popup_input.end();
                if !self.frame.poll_capped() && ((app.has_poll() && (popup_handler_ran || tx.request_poll)) || cold_follow(&tx)) {
                    self.poll_follow_ups_staged(
                        app,
                        &mut tx,
                        &mut ran,
                        &mut ran_shared,
                        &mut ran_layout,
                        &mut why,
                        &mut pointer_hover,
                        &mut popup_handler_ran,
                        &mut frame_had_input,
                        #[cfg(debug_assertions)]
                        &mut ran_other,
                    );
                }
                end_of_frame.extend_from(&mut tx);
                self.latch_requests(app, &mut tx);
            }
        }
        self.release_files();
        self.schedule_tx_wakes(&mut tx);
        if self.edit.caret_watch && self.caret_moved(None) {
            self.commit.dirty = true;
        }
        if self.app_drag_view_dirty() {
            self.commit.dirty = true;
        }
        let read_moved = self.layout_reads_moved();
        self.commit.set_read_moved(read_moved);
        if self.tree.has_pixel_aspect && self.pixel_aspect_changed() {
            self.commit.relayout = true;
        }
        let settling = self.commit.is_settling();
        let has_scroll_request = tx.scroll_asked() || self.edit.caret_follow;
        let retained_dirty = self.commit.retained.prune_and_has_live();
        let shifted = !(self.commit.dirty || self.commit.relayout || settling)
            && self.virtual_window_changed();
        // When a scroll request is about to move viewports and nothing else needs a commit,
        // wait for the request so we remount once at the new offset instead of filling the old one.
        let defer_shift = shifted
            && !self.has_unhydrated_virtual_prefix()
            && !ran
            && !ran_layout
            && !read_moved
            && !tx.commit.lands()
            && has_scroll_request;
        if ran_shared {
            app.notify_state_changed();
        }
        let besides = self.commit.dirty
            || self.commit.relayout
            || settling
            || retained_dirty
            || (shifted && !defer_shift);
        let other = ran || besides;
        self.count_layout_echo(ran_layout || read_moved, other);
        if other || ran_layout || read_moved {
            if self.commit.relayout && !ran && !self.commit.dirty {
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
            self.settled = tx.commit.lands();
            self.commit.set_state_unchanged(
                !ran && !self.commit.dirty && !ran_layout && !settling && self.commit.commits > 0,
            );
            #[cfg(debug_assertions)]
            if ran_other || besides || ran_layout || read_moved {
                self.frame.clear_live_check();
            }
            let tracing = self.tracing();
            {
                let _motion = StageGuard::enter(FrameStage::Motion);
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
            }
            let flag = |on: bool, bit: u16| if on { bit } else { 0 };
            // Motion has a cause: the user, in this window. A commit nothing in this frame's
            // input asked for shows what it brings in its final state (`Tx::unprompted`).
            tx.unprompted =
                self.motion.motion_needs_cause() && why & CommitWhy::INPUT == 0 && !tx.asked_motion;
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
                why | flag(self.commit.dirty, CommitWhy::DIRTY)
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
        }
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
        #[cfg(test)]
        if let Some(publish) = tests::MID_FRAME.with(|hook| hook.borrow_mut().take()) {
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
        if let Some(trace) = tx.take_cold(|cold| &mut cold.trace) {
            for event in trace.events {
                self.trace_event(event);
            }
            for (name, kind, value) in trace.channels {
                self.trace_channel(name, kind, value);
            }
        }
        self.sync_app_drag_preview(app, self.commit.commits != commits0);
        let instant_scroll = tx.commit.snaps() || self.settled;
        let frame_no_commit = !ran
            && !handler_ran
            && !interaction_changed
            && !drag_cancelled
            && !ran_layout
            && !read_moved
            && !spell_marked
            && !live_animating
            && !live_size.relaid_out
            && !live_size.layout_reads_moved
            && !self.settled
            && self.commit.commits == commits0;
        self.paint.fast.frame_quiet = frame_no_commit && !live_mutated && !self.live_pending();
        self.paint.fast.frame_pixels_candidate = frame_no_commit && !live_mutated;
        self.paint.fast.frame_active_shape_candidate = frame_no_commit
            && !frame_had_input
            && !live_mutated
            && !self.needs_commit()
            && !self.commit.relayout
            && !self.text.async_fallbacks_ready();
        let mut animating = self.step_motion(app, dt, instant_scroll, commits0 == 0 || instant_scroll);
        let mut extra_anim =
            live_animating || live_size.layout_reads_moved || self.host.keyboard_inset_animating();
        if self.paint.has_presenter() {
            let _motion = StageGuard::enter(FrameStage::Motion);
            extra_anim |= self.step_retained_present_after_motion();
        }
        animating |= extra_anim;
        let prev_non_text_fill = self.motion.non_text_fill_animating() || extra_anim;
        self.paint.fast.frame_quiet = false;
        self.paint.fast.frame_pixels_candidate = false;
        self.paint.fast.frame_active_shape_candidate = false;
        if self.deliver_popup_menu_fallback_after_paint(app, &mut tx, Some(&mut end_of_frame)) {
            animating |= self.step_motion(app, 0.0, true, true);
        }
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
        if live_animating {
            self.motion.add_anim_sources(AnimSource::LIVE);
        }
        if self.time_scale <= 0.0 {
            self.motion.set_anim_sources(0);
            self.motion.set_non_text_fill_animating(false);
        }
        if filling {
            self.motion.add_anim_sources(AnimSource::VIRTUAL_FILL);
            self.motion.or_non_text_fill_animating(true);
        }
        self.animating = (animating && self.time_scale > 0.0) || filling;
        self.finish_keep_frame_telemetry(
            self.commit.commits != commits0,
            self.commit.retained.stats.splices != retained_splices0,
            paint_hits,
            paint_misses,
        );
        #[cfg(debug_assertions)]
        if !self.paint.is_snapshot() {
            let clear = self.clear_color();
            let opaque = !self.surfaces.is_empty()
                || !self.paint.materials().is_empty()
                || self.paint.videos_active()
                || self.paint.animated_icons()
                || self.paint.shader_clocks_active()
                || self.paint.has_active_retained_layers();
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
        }
        if crate::tooling::interaction::on() {
            let _commit = stage_if(self.commit.commits != commits0, FrameStage::Commit);
            self.interaction_built();
        }
        self.fulfill_headless_subtree_captures();
        if !end_of_frame.open_urls.is_empty() {
            self.open_urls(end_of_frame.open_urls);
        }
        if !end_of_frame.open_paths.is_empty() {
            self.open_paths(end_of_frame.open_paths);
        }
        if !end_of_frame.open_with_paths.is_empty() {
            self.open_paths_with(end_of_frame.open_with_paths);
        }
        if !end_of_frame.look_ups.is_empty() {
            self.queue_look_ups(end_of_frame.look_ups);
        }
        if !end_of_frame.haptics.is_empty() {
            let now = self.clock;
            self.host.haptics.push_at(end_of_frame.haptics, now);
        }
        self.pointer.hover_hold_frame_ends();
        self.animating
    }
}
