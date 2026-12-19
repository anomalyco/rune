//! Bounded same-turn follow-up drain: a turn does not end with work that it itself queued still
//! waiting; it repeats follow-up rounds while due work remains, at most [`MAX_POLL_ROUNDS`]
//! times, and then stops, logging a debug-only warning once and scheduling a continuation wake
//! so a self-requeueing handler or poll cannot spin the host.
//!
//! Shared by hidden and covered wakes (draining input that `poll` or a handler queued without
//! drawing) and by the visible frame loop for same-turn `poll <-> handlers` follow-up rounds.

use super::EndOfFrameRequests;
use crate::machine::Effects;
use crate::runtime::*;

/// Maximum follow-up rounds a single turn may run to drain work that it itself queued
/// (matching [`super::mount::MAX_MOUNT_ROUNDS`] = 4), so a self-requeueing callback cannot
/// spin a window.
#[doc(hidden)] pub const MAX_POLL_ROUNDS: usize = super::mount::MAX_MOUNT_ROUNDS;

/// Explicit state of a bounded same-turn follow-up drain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum DrainState {
    /// Initial pass has not yet triggered a follow-up round.
    #[default]
    Active,
    /// Follow-up round `rounds` (`1..=MAX_POLL_ROUNDS`) is running.
    Draining { rounds: usize },
    /// No same-turn work remained, or [`MAX_POLL_ROUNDS`] was reached.
    Done { capped: bool },
}

/// Observation after a turn's initial step or after a follow-up round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DrainEvent {
    /// `more` is whether the turn left same-turn work waiting.
    StepDone { more: bool },
}

/// Effect emitted by [`step_drain`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DrainEffect {
    /// Run one bounded follow-up round (`round` is 1-based, up to [`MAX_POLL_ROUNDS`]).
    FollowUp { round: usize },
    /// [`MAX_POLL_ROUNDS`] was exhausted with work still waiting: stop and defer continuation.
    Capped,
}

/// Outcome of [`drain_turn`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DrainOutcome {
    /// Number of follow-up rounds executed (`0..=MAX_POLL_ROUNDS`).
    pub rounds: usize,
    /// `true` when [`MAX_POLL_ROUNDS`] was reached with work still waiting.
    pub capped: bool,
}

/// Advances [`DrainState`] after a round finishes: emits [`DrainEffect::FollowUp`] while `more`
/// holds and fewer than [`MAX_POLL_ROUNDS`] follow-up rounds have run; emits
/// [`DrainEffect::Capped`] if `more` still holds at the cap, then transitions to
/// [`DrainState::Done`].
#[doc(hidden)] pub fn step_drain(
    state: &mut DrainState,
    event: DrainEvent,
) -> Effects<DrainEffect> {
    let DrainEvent::StepDone { more } = event;
    let ran = match *state {
        DrainState::Active => 0,
        DrainState::Draining { rounds } => rounds,
        DrainState::Done { .. } => return Effects::none(),
    };
    if !more {
        *state = DrainState::Done { capped: false };
        Effects::none()
    } else if ran < MAX_POLL_ROUNDS {
        let round = ran + 1;
        *state = DrainState::Draining { rounds: round };
        Effects::one(DrainEffect::FollowUp { round })
    } else {
        *state = DrainState::Done { capped: true };
        Effects::one(DrainEffect::Capped)
    }
}

/// Runs follow-up rounds while `has_more` reports same-turn work queued by the current turn,
/// bounded to [`MAX_POLL_ROUNDS`]. When the cap is reached with work still waiting, logs the
/// debug-only cap warning once and returns `DrainOutcome { capped: true, .. }` so the caller
/// schedules a continuation without spinning.
#[doc(hidden)] pub fn drain_turn<C>(
    ctx: &mut C,
    mut has_more: impl FnMut(&C) -> bool,
    mut run_round: impl FnMut(&mut C, usize),
) -> DrainOutcome {
    let mut state = DrainState::Active;
    let mut rounds = 0;
    loop {
        let effects = step_drain(
            &mut state,
            DrainEvent::StepDone {
                more: has_more(ctx),
            },
        );
        match effects.into_iter().next() {
            Some(DrainEffect::FollowUp { round }) => {
                rounds = round;
                run_round(ctx, round);
            }
            Some(DrainEffect::Capped) => {
                crate::runtime::tooling_hooks::poll_round_cap(MAX_POLL_ROUNDS);
                return DrainOutcome {
                    rounds,
                    capped: true,
                };
            }
            None => {
                return DrainOutcome {
                    rounds,
                    capped: false,
                };
            }
        }
    }
}

impl RuntimeCore {
    /// Runs a batch of queued actions inside `frame_step`, preserving split-commit routing
    /// boundaries and tracking whether any non-`live_only`, non-layout-observer handler ran.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn run_action_queue(
        &mut self,
        app: &mut dyn AppDriver,
        queue: ActionQueue,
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
        if queue.is_empty() { self.recycle_action_queue(queue); return; }
        self.run_action_queue_active(
            app, queue, tx, ran, ran_shared, ran_layout, why, pointer_hover, handler_ran, drag_cancelled,
            #[cfg(debug_assertions)] ran_other,
        );
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn run_action_queue_active(
        &mut self,
        app: &mut dyn AppDriver,
        queue: ActionQueue,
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
        struct ClearWheelDrain<'a>(&'a mut RuntimeCore);
        impl Drop for ClearWheelDrain<'_> {
            fn drop(&mut self) {
                self.0.scroll.clear_wheel_drain();
            }
        }
        let rt = ClearWheelDrain(self);
        rt.0.run_action_queue_inner(
            app, queue, tx, ran, ran_shared, ran_layout, why, pointer_hover, handler_ran,
            drag_cancelled,
            #[cfg(debug_assertions)]
            ran_other,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn run_action_queue_inner(
        &mut self,
        app: &mut dyn AppDriver,
        queue: ActionQueue,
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
        let mut pending_actions = queue.into_deque();
        self.scroll
            .begin_wheel_drain(pending_actions.iter().map(|q| &q.action));
        let mut cancel_seq = self.pointer.cancel_pointer_seq;
        let mut deferred_text_edit: Option<input::action::DeferredTextEdit> = None;
        let _input_stage =
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Input);
        while let Some(queued) = pending_actions.pop_front() {
            if tx.cold().is_some_and(|cold| cold.paste > 0) {
                self.latch_paste_requests(tx);
            }
            let ext = queued
                .mods_snapshot
                .map_or(self.kbd.key_modifier_state, |s| s.key_modifier_state);
            if self
                .edit
                .paste_queue
                .should_buffer(&queued.action, self.kbd.key_platform, ext)
            {
                let mut queued = queued;
                queued.mods_snapshot.get_or_insert(ModifiersSnapshot {
                    mods: self.kbd.held_mods,
                    key_modifier_state: self.kbd.key_modifier_state,
                });
                if let Some(flushed) = self.edit.paste_queue.buffer_or_overflow(queued) {
                    for item in flushed.into_iter().rev() {
                        pending_actions.push_front(item);
                    }
                }
                continue;
            }
            let Queued {
                mut action,
                at,
                input,
                space_suppressed,
                press_activation,
                a11y_fence,
                mods_snapshot,
            } = queued;
            if let Some(gesture) = scroll_x::wheel_action_gesture(&action) {
                self.scroll.take_draining_wheel(gesture);
            }
            if let Some(fence) = a11y_fence
                && !self.verify_queued_a11y_fence(fence)
            {
                continue;
            }
            if *drag_cancelled {
                match &action {
                    Action::Drag(_, d, _) | Action::DragRepeat(_, d, _)
                        if d.phase != Phase::Down =>
                    {
                        continue;
                    }
                    Action::Drag(_, d, _) if d.phase == Phase::Down => *drag_cancelled = false,
                    _ => {}
                }
            }
            if matches!(
                action,
                Action::Key { stage: false, .. }
                    | Action::Physical(crate::PhysicalInput::Key { pressed: true, .. }, _, _)
                    | Action::KeyboardEdit { .. }
            ) {
                crate::marks::input_handled(true);
            }
            *pointer_hover |= matches!(
                action,
                Action::Hover(_) | Action::HoverChange(_, true) | Action::HoverFocus(Some(_))
            );
            // The user's own key or press takes over from a `Tx::focus_when_shown` still waiting.
            if matches!(
                action,
                Action::Key { stage: false, .. }
                    | Action::Physical(crate::PhysicalInput::Key { pressed: true, .. }, _, _)
                    | Action::KeyboardEdit { .. }
                    | Action::Press(..)
                    | Action::Focus(..)
            ) {
                self.kbd.focus_owed = None;
                self.kbd.pending_virtual_focus = None;
            }
            // State may have requested focus on a newly mounted field. Resolve the new tree before
            // routing this frame's text, not after it has gone to the previous field.
            let routed = matches!(
                &action,
                Action::Key { .. }
                    | Action::KeyUp(_)
                    | Action::Keymap(_)
                    | Action::Physical(..)
                    | Action::Ime(_)
                    | Action::EditCommands(_)
                    | Action::FinishIme { .. }
                    | Action::KeyboardEdit { .. }
                    | Action::KeyboardClosed(_)
                    | Action::Paste(..)
                    | Action::Files(_)
                    | Action::SecondaryRepost { .. }
                    | Action::WheelRepost(_)
            );
            if routed {
                self.latch_playground(app, tx);
                self.latch_focus(tx);
                if let Some(picked) = tx.take_cold(|cold| &mut cold.field_menu_resolution) {
                    self.latch_field_menu_resolution(app, picked, tx);
                }
                if let Some(picked) = tx.take_cold(|cold| &mut cold.popup_menu_resolution) {
                    self.latch_popup_menu_resolution(app, picked, tx);
                }
                self.latch_drop_finishes(tx);
                for token in tx.take_cold(|cold| &mut cold.retained_invalidations) {
                    if token.invalidate() && !self.commit.retained.owns_token(&token) {
                        self.commit.dirty = true;
                    }
                }
            }
            let retained_routed = routed && self.commit.retained.prune_and_has_live();
            let scroll_tell = self.scroll_tell_pending();
            let dirty = self.commit.dirty || scroll_tell;
            // Both callbacks see ordinary &mut S. Observe the poll's tree now, without drawing it
            // or advancing time. A key already needed this same routing boundary.
            let split = self.motion.motion_needs_cause()
                && *why & CommitWhy::POLL != 0
                && (input || routed);
            let text_kind =
                input::action::classify_text_action(&action, ext.hyper() || ext.xkb_meta());
            let defer_route_commit = deferred_text_edit.is_some_and(|t| {
                !split
                    && !dirty
                    && !retained_routed
                    && tx.reveals_asked().is_empty()
                    && tx.cold().is_none_or(|c| c.select.is_none())
                    && !self.commit.is_settling()
                    && !self.kbd.armed_space.is_held()
                    && self.kbd.focus_request.is_none()
                    && self.kbd.pending_focus_step.is_none()
                    && t.matches(self)
                    && t.allows(text_kind)
            });
            if !defer_route_commit
                && (split
                    || (*ran || dirty || retained_routed || !tx.reveals_asked().is_empty())
                        && routed)
            {
                if split {
                    let deferred = EndOfFrameRequests::take_from(tx);
                    self.latch_requests(app, tx);
                    deferred.restore_into(tx);
                }
                if *ran || dirty || retained_routed {
                    if retained_routed
                        && !*ran
                        && !dirty
                        && !self.commit.is_settling()
                        && !*ran_layout
                    {
                        self.commit.set_state_unchanged(self.commit.commits > 0);
                    }
                    if retained_routed {
                        *why |= CommitWhy::RETAINED;
                    }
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
                    let other_work = *ran
                        || self.commit.dirty
                        || self.commit.relayout
                        || self.commit.is_settling()
                        || retained_routed;
                    let saved_scroll_tell_tx = (tx.commit, tx.preserve_scroll_slack);
                    let snapped_scroll_tell =
                        super::step::apply_pure_deferred_scroll_tell(tx, scroll_tell, other_work);
                    self.settled |= tx.commit.lands();
                    #[cfg(debug_assertions)]
                    if *ran_other || dirty || *ran_layout {
                        self.frame.clear_live_check();
                    }
                    self.capture_highlight_read_anchors(tx);
                    self.capture_keeps(tx);
                    tx.unprompted = self.motion.motion_needs_cause()
                        && *why & CommitWhy::INPUT == 0
                        && !tx.asked_motion;
                    if split && tx.unprompted {
                        tx.commit = tx.commit.without_input();
                    }
                    if routed {
                        *why |= CommitWhy::ROUTE;
                    }
                    if dirty {
                        *why |= CommitWhy::DIRTY;
                    }
                    if scroll_tell {
                        if other_work {
                            self.scroll.tell_followups = 0;
                        } else {
                            self.scroll.tell_followups &= !super::motion::SCROLL_TELL_PENDING;
                            self.count_layout_echo(true, false);
                        }
                    }
                    self.commit_for(app, tx, std::mem::take(why));
                    if snapped_scroll_tell {
                        (tx.commit, tx.preserve_scroll_slack) = saved_scroll_tell_tx;
                    }
                    #[cfg(debug_assertions)]
                    {
                        let check = self.frame.take_live_check();
                        self.compare_live_check(check);
                        *ran_other = false;
                    }
                    self.apply_keeps(app);
                    self.finish_deferred_field_menu(app, tx, None);
                    self.finish_deferred_popup_menu(app, tx, None);
                    let pending_reveals = self.frame.pending.take_cold(|c| &mut c.scroll_to);
                    if !pending_reveals.is_empty() {
                        tx.cold_mut().scroll_to.extend(pending_reveals);
                    }
                    *ran = false;
                }
                if split {
                    self.finish_scroll_requests(app, tx, false);
                    tx.commit = Commit::Animate;
                    tx.unprompted = false;
                    tx.asked_motion = false;
                    tx.clear_commit_asks();
                    tx.motion = None;
                    tx.color_motion = None;
                    tx.follow_edge = false;
                    *ran_layout = false;
                } else if !tx.reveals_asked().is_empty() {
                    let released = tx
                        .cold()
                        .filter(|cold| !cold.scroll_releases.is_empty())
                        .map(|cold| cold.scroll_releases.clone())
                        .map(|keys| self.release_stick_bottoms(&keys))
                        .unwrap_or_default();
                    self.drop_scroll_holds();
                    for r in tx.take_cold(|cold| &mut cold.scroll_to) {
                        self.reveal_row(app, &r, tx.commit.snaps(), &released);
                    }
                }
                deferred_text_edit = None;
            }
            if let Some(fence) = a11y_fence
                && !self.verify_queued_a11y_fence(fence)
            {
                continue;
            }
            match &mut action {
                Action::Drag(_, d, _)
                | Action::DragRepeat(_, d, _)
                | Action::EdgeDrag(_, d)
                | Action::LongPressDrag(_, d) => d.frame_id = self.frame.active_frame_id(),
                _ => {}
            }
            let _input = crate::input::time::scope(at);
            if matches!(action, Action::Key { .. } | Action::Physical(..))
                && let Some(request) = tx.take_cold(|cold| &mut cold.select)
            {
                let from_change = tx.take_cold(|cold| &mut cold.select_from_change);
                self.apply_select_request(app, request, from_change);
            }
            if matches!(
                action,
                Action::Layout(..)
                    | Action::ScreenLayout(..)
                    | Action::DrawnLayout(_, _, false)
                    | Action::VisibleRows(..)
                    | Action::FullyVisibleRows(..)
                    | Action::VisibleRowsDetail(..)
            ) {
                *ran_layout |= self
                    .run_action(app, action, press_activation, mods_snapshot, tx)
                    .ran;
                deferred_text_edit = None;
            } else {
                let observer = matches!(
                    action,
                    Action::DrawnLayout(..)
                        | Action::Visible(..)
                        | Action::Intersection(..)
                        | Action::AtBottom(..)
                        | Action::ScrollSnap(..)
                        | Action::GrowthSettled(..)
                        | Action::FarFromBottom(..)
                        | Action::NearTop(..)
                );
                #[cfg(debug_assertions)]
                let checks = self.frame.live_checks();
                if matches!(
                    action,
                    Action::Physical(crate::PhysicalInput::Modifiers(_), _, _)
                ) {
                    self.kbd.set_defer_modifier_releases(
                        input::modifier_keys::upcoming_physical_releases(
                            pending_actions.make_contiguous(),
                        ),
                    );
                }
                let had_non_deferred_ran = *ran && deferred_text_edit.is_none();
                #[cfg_attr(not(feature = "text-edit"), allow(unused_mut))]
                let mut input = input;
                let mut text_kind = text_kind;
                self.kbd.space_arm_suppressed = space_suppressed;
                let burst_res = {
                    #[cfg(feature = "text-edit")]
                    {
                        if !had_non_deferred_ran
                            && deferred_text_edit.is_none()
                            && !*drag_cancelled
                            && a11y_fence.is_none()
                            && press_activation.is_none()
                            && !self.commit.dirty
                            && !self.scroll_tell_pending()
                            && !self.commit.is_settling()
                            && tx.reveals_asked().is_empty()
                            && tx.cold().is_none_or(|c| c.select.is_none())
                        {
                            self.try_run_exclusive_text_edit_burst(
                                app,
                                action,
                                at,
                                input,
                                space_suppressed,
                                mods_snapshot,
                                ext.hyper() || ext.xkb_meta(),
                                &mut pending_actions,
                                tx,
                                &mut input,
                            )
                        } else {
                            Err(action)
                        }
                    }
                    #[cfg(not(feature = "text-edit"))]
                    {
                        Err(action)
                    }
                };
                let res = match burst_res {
                    Ok((res, last_kind)) => {
                        text_kind = last_kind;
                        if res.ran { self.commit.note_state_mutated(); }
                        res
                    }
                    Err(action) => self.run_action(app, action, press_activation, mods_snapshot, tx),
                };
                self.kbd.space_arm_suppressed = false;
                #[cfg(debug_assertions)]
                let non_live = res.ran && checks == self.frame.live_checks();
                #[cfg(not(debug_assertions))]
                let non_live = res.ran;
                #[cfg(debug_assertions)]
                {
                    *ran_other |= non_live;
                }
                if !observer {
                    *handler_ran |= non_live;
                }
                *ran |= res.ran;
                *ran_shared |= res.shared;
                if res.ran {
                    *why |= if input {
                        CommitWhy::INPUT
                    } else {
                        CommitWhy::DIRTY
                    };
                } else if res.retained_only && input {
                    *why |= CommitWhy::INPUT;
                }
                deferred_text_edit = self.next_deferred_text_edit(
                    app,
                    deferred_text_edit,
                    text_kind,
                    had_non_deferred_ran,
                    res,
                    tx,
                );
            }
            if self.commit.panic.caught_in_frame() {
                break;
            }
            if self.has_raw_touch_replay() {
                deferred_text_edit = None;
                self.flush_raw_touch_replay(
                    app,
                    tx,
                    ran,
                    ran_shared,
                    why,
                    handler_ran,
                    drag_cancelled,
                    #[cfg(debug_assertions)]
                    ran_other,
                );
                if self.commit.panic.caught_in_frame() {
                    break;
                }
                if self.pointer.cancel_pointer_seq != cancel_seq {
                    cancel_seq = self.pointer.cancel_pointer_seq;
                    let mut unended = self.pointer.cancelled_gesture_owners.take();
                    pending_actions.retain_mut(|q| match &mut q.action {
                        Action::Gesture(chain, g) => g.retain_after_cancel(chain, unended.as_deref_mut()),
                        _ => true,
                    });
                }
            }
            if self.run_pick_reads(app, tx) {
                deferred_text_edit = None;
            }
            if self.commit.panic.caught_in_frame() {
                break;
            }
            if tx
                .cold()
                .is_some_and(|c| c.cancel_pointer || c.handoff_drag_out.is_some())
            {
                deferred_text_edit = None;
            }
            *drag_cancelled |= self.flush_cancel_pointer(
                app,
                tx,
                ran,
                ran_shared,
                why,
                handler_ran,
                #[cfg(debug_assertions)]
                ran_other,
            );
            if self.commit.panic.caught_in_frame() {
                break;
            }
            if self.pointer.cancel_pointer_seq != cancel_seq {
                cancel_seq = self.pointer.cancel_pointer_seq;
                let mut unended = self.pointer.cancelled_gesture_owners.take();
                pending_actions.retain_mut(|q| match &mut q.action {
                    Action::Gesture(chain, g) => g.retain_after_cancel(chain, unended.as_deref_mut()),
                    _ => true,
                });
            }
        }
        self.recycle_action_deque(pending_actions);
    }

    /// Runs bounded same-frame follow-up `poll <-> handlers` rounds through [`drain_turn`]
    /// (at most [`MAX_POLL_ROUNDS`]) before the main commit, preserving `CommitWhy::INPUT` and
    /// the frame's `polled_at()` clock.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn run_poll_follow_ups(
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
        let poll_clock = self.polled_at();
        struct Ctx<'a> {
            rt: &'a mut RuntimeCore,
            app: &'a mut dyn AppDriver,
            tx: &'a mut Tx,
            ran: &'a mut bool,
            ran_shared: &'a mut bool,
            ran_layout: &'a mut bool,
            why: &'a mut u16,
            pointer_hover: &'a mut bool,
            handler_ran: &'a mut bool,
            frame_had_input: &'a mut bool,
            #[cfg(debug_assertions)]
            ran_other: &'a mut bool,
        }
        let mut ctx = Ctx {
            rt: self,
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
        };
        let outcome = drain_turn(
            &mut ctx,
            |c| {
                !c.rt.commit.panic.caught_in_frame()
                    && ((c.app.has_poll() && (*c.handler_ran || c.tx.request_poll))
                        || c.tx.cold().is_some_and(|cold| {
                            !cold.keys.is_empty()
                                || !cold.dispatch_actions.is_empty()
                                || cold.keymap_op.is_some()
                                || cold.cancel_pending_key_sequence
                        })
                        || (c.rt.frame.queue.has_input() && !c.rt.files_held()))
            },
            |c, _| {
                let need_poll = c.app.has_poll()
                    && (std::mem::take(c.handler_ran)
                        || std::mem::take(&mut c.tx.request_poll))
                    && !c.rt.is_panicked();
                if need_poll {
                    let mut one = c.rt.transaction(c.app);
                    one.clock = poll_clock;
                    one.input_waiting = *c.frame_had_input || c.rt.frame.queue.has_input();
                    match c.rt.run_poll_step(c.app, poll_clock, &mut one, true) {
                        Some(changed) => {
                            if changed {
                                *c.ran = true;
                                if !one.stays_local() {
                                    *c.ran_shared = true;
                                }
                                #[cfg(debug_assertions)]
                                {
                                    *c.ran_other = true;
                                }
                                *c.why |= CommitWhy::POLL;
                                c.rt.commit.watch.meter.poll();
                            }
                            merge(c.tx, one);
                        }
                        None => {
                            *c.ran = true;
                            *c.ran_shared = true;
                            #[cfg(debug_assertions)]
                            {
                                *c.ran_other = true;
                            }
                            *c.why |= CommitWhy::DIRTY;
                            return;
                        }
                    }
                }
                for ev in c.tx.take_cold(|cold| &mut cold.keys) {
                    c.rt.key(ev);
                }
                c.rt.latch_keymap(c.tx);
                let mut drag_cancelled = c.rt.flush_cancel_pointer(
                    c.app,
                    c.tx,
                    c.ran,
                    c.ran_shared,
                    c.why,
                    c.handler_ran,
                    #[cfg(debug_assertions)]
                    c.ran_other,
                );
                c.rt.pointer.cancelled_gesture_owners = None;
                if !c.rt.frame.queue.is_empty() && !c.rt.files_held() {
                    *c.frame_had_input |= c.rt.frame.queue.has_input();
                    let ended: Vec<_> = c.rt.pointer.drag_ends.borrow_mut().drain(..).collect();
                    let q = order_drag_ends(
                        c.rt.take_action_queue(),
                        ended,
                        &mut c.rt.pointer.drags_open,
                    );
                    let q = c.rt.hold_files(q, *c.ran || c.rt.commit.dirty || c.rt.scroll_tell_pending());
                    c.rt.run_action_queue(
                        c.app,
                        q,
                        c.tx,
                        c.ran,
                        c.ran_shared,
                        c.ran_layout,
                        c.why,
                        c.pointer_hover,
                        c.handler_ran,
                        &mut drag_cancelled,
                        #[cfg(debug_assertions)]
                        c.ran_other,
                    );
                }
            },
        );
        if outcome.capped {
            self.frame.set_poll_capped(true);
            if *handler_ran || std::mem::take(&mut tx.request_poll) {
                self.schedule_wakes_from(poll_clock, [std::time::Duration::ZERO]);
            }
        }
    }
}
