//! Bounded same-turn follow-up drain: a turn does not end with work that it itself queued still
//! waiting; it repeats follow-up rounds while due work remains, at most [`MAX_POLL_ROUNDS`]
//! times, and then stops, logging a debug-only warning once and scheduling a continuation wake
//! so a self-requeueing handler or poll cannot spin the host.
//!
//! Shared by hidden and covered wakes (draining input that `poll` or a handler queued without
//! drawing) and by the visible frame loop for same-turn `poll <-> handlers` follow-up rounds.

use std::collections::VecDeque;

use super::EndOfFrameRequests;
use crate::machine::Effects;
use crate::runtime::input::action::{ActionResult, DeferredTextEdit, TextActionKind};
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
#[inline]
#[doc(hidden)] pub fn drain_turn<C>(
    ctx: &mut C,
    mut has_more: impl FnMut(&C) -> bool,
    mut run_round: impl FnMut(&mut C, usize),
) -> DrainOutcome {
    let mut step = |round: Option<usize>| match round {
        None => has_more(ctx),
        Some(r) => { run_round(ctx, r); false }
    };
    drain_turn_dyn(&mut step)
}

#[inline(never)]
fn drain_turn_dyn(step: &mut dyn FnMut(Option<usize>) -> bool) -> DrainOutcome {
    let mut state = DrainState::Active;
    let mut rounds = 0;
    loop {
        match step_drain(&mut state, DrainEvent::StepDone { more: step(None) }).into_iter().next() {
            Some(DrainEffect::FollowUp { round }) => { rounds = round; step(Some(round)); }
            Some(DrainEffect::Capped) => {
                crate::runtime::tooling_hooks::poll_round_cap(MAX_POLL_ROUNDS);
                return DrainOutcome { rounds, capped: true };
            }
            None => return DrainOutcome { rounds, capped: false },
        }
    }
}

struct DrainCtx<'a> {
    tx: &'a mut Tx,
    ran: &'a mut bool,
    ran_shared: &'a mut bool,
    ran_layout: &'a mut bool,
    why: &'a mut u16,
    handler_ran: &'a mut bool,
    drag_cancelled: &'a mut bool,
    #[cfg(debug_assertions)] ran_other: &'a mut bool,
    cancel_seq: u64,
    deferred_text_edit: Option<DeferredTextEdit>,
}

#[derive(Clone, Copy)]
struct RouteCommitFlags {
    split: bool, routed: bool, dirty: bool, retained_routed: bool, scroll_tell: bool,
    text_kind: TextActionKind,
}

#[derive(Clone, Copy)]
struct ActionMeta {
    #[cfg(feature = "text-edit")] at: Option<crate::time::Instant>,
    #[cfg(feature = "text-edit")] ext_mod: bool,
    input: bool,
    space_suppressed: bool,
    press_activation: Option<crate::PressActivation>,
    mods_snapshot: Option<ModifiersSnapshot>,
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
        let mut ctx = DrainCtx {
            tx, ran, ran_shared, ran_layout, why, handler_ran, drag_cancelled,
            #[cfg(debug_assertions)] ran_other,
            cancel_seq: self.pointer.cancel_pointer_seq,
            deferred_text_edit: None,
        };
        let rt = ClearWheelDrain(self);
        rt.0.run_action_queue_inner(app, queue, pointer_hover, &mut ctx);
    }

    fn run_action_queue_inner(
        &mut self,
        app: &mut dyn AppDriver,
        queue: ActionQueue,
        pointer_hover: &mut bool,
        ctx: &mut DrainCtx<'_>,
    ) {
        let mut pending_actions = queue.into_deque();
        self.begin_wheel_drain_batch(&pending_actions);
        let _input_stage =
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Input);
        while let Some(queued) = pending_actions.pop_front() {
            if ctx.tx.cold().is_some_and(|cold| cold.paste > 0) {
                self.latch_paste_requests_cold(ctx.tx);
            }
            let ext = queued
                .mods_snapshot
                .map_or(self.kbd.key_modifier_state, |s| s.key_modifier_state);
            if self.edit.paste_queue.should_buffer(&queued.action, self.kbd.key_platform, ext) {
                self.buffer_paste_queued_cold(queued, &mut pending_actions);
                continue;
            }
            let Queued {
                mut action, at, input, space_suppressed, press_activation, a11y_fence, mods_snapshot,
            } = queued;
            if let Some(gesture) = scroll_x::wheel_action_gesture(&action) {
                self.scroll.take_draining_wheel(gesture);
            }
            if let Some(fence) = a11y_fence && !self.verify_a11y_fence_cold(fence) { continue; }
            if *ctx.drag_cancelled {
                match &action {
                    Action::Drag(_, d, _) | Action::DragRepeat(_, d, _) if d.phase != Phase::Down => continue,
                    Action::Drag(_, d, _) if d.phase == Phase::Down => *ctx.drag_cancelled = false,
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
                    | Action::KeyboardEdit { .. } | Action::Press(..) | Action::Focus(..) | Action::FocusControl(_)
            ) {
                self.kbd.focus_owed = None;
                self.kbd.pending_virtual_focus = None;
            }
            // State may have requested focus on a newly mounted field. Resolve the new tree before
            // routing this frame's text, not after it has gone to the previous field.
            let routed = matches!(
                &action,
                Action::Key { .. } | Action::KeyUp(_) | Action::Keymap(_) | Action::Physical(..)
                    | Action::Ime(_) | Action::EditCommands(_) | Action::FinishIme { .. }
                    | Action::KeyboardEdit { .. } | Action::KeyboardClosed(_) | Action::Paste(..)
                    | Action::Files(_) | Action::PrimaryRepost(_) | Action::SecondaryRepost { .. } | Action::WheelRepost(_)
            );
            if routed { self.latch_routed_action(app, ctx.tx); }
            let retained_routed = routed && self.commit.retained.prune_and_has_live();
            let scroll_tell = self.scroll_tell_pending();
            let dirty = self.commit.dirty || scroll_tell;
            // Both callbacks see ordinary &mut S. Observe the poll's tree now, without drawing it
            // or advancing time. A key already needed this same routing boundary.
            let split = self.motion.motion_needs_cause()
                && *ctx.why & CommitWhy::POLL != 0
                && (input || routed);
            let ext_mod = ext.hyper() || ext.xkb_meta();
            let text_kind = if routed {
                input::action::classify_text_action(&action, ext_mod)
            } else {
                TextActionKind::None
            };
            if split || (routed && (*ctx.ran || dirty || retained_routed || !ctx.tx.reveals_asked().is_empty())) {
                self.flush_route_commit(app, ctx, RouteCommitFlags {
                    split, routed, dirty, retained_routed, scroll_tell, text_kind,
                });
            }
            if let Some(fence) = a11y_fence && !self.verify_a11y_fence_cold(fence) { continue; }
            match &mut action {
                Action::Drag(_, d, _) | Action::DragRepeat(_, d, _)
                | Action::EdgeDrag(_, d) | Action::LongPressDrag(_, d) => {
                    d.frame_id = self.frame.active_frame_id();
                }
                _ => {}
            }
            let _input = crate::input::time::scope(at);
            if matches!(action, Action::Key { .. } | Action::Physical(..))
                && ctx.tx.cold().is_some_and(|cold| cold.select.is_some())
            {
                self.apply_pending_select_cold(app, ctx.tx);
            }
            let meta = ActionMeta {
                #[cfg(feature = "text-edit")] at,
                #[cfg(feature = "text-edit")] ext_mod,
                input, space_suppressed, press_activation, mods_snapshot,
            };
            if matches!(
                action,
                Action::Layout(..) | Action::ScreenLayout(..) | Action::LayoutBounds(..) | Action::DrawnLayout(..)
                    | Action::VisibleRows(..) | Action::FullyVisibleRows(..)
                    | Action::VisibleRowsDetail(..) | Action::Visible(..) | Action::VisibleGone(..) | Action::Intersection(..)
                    | Action::AtBottom(..) | Action::ScrollSnap(..) | Action::GrowthSettled(..)
                    | Action::FarFromBottom(..) | Action::NearTop(..)
            ) {
                self.run_observer_action(app, action, meta, ctx);
            } else {
                #[cfg(debug_assertions)] let checks = self.frame.live_checks();
                if matches!(action, Action::Physical(crate::PhysicalInput::Modifiers(_), _, _)) {
                    self.defer_modifier_releases_cold(&mut pending_actions);
                }
                let had_non_deferred_ran = *ctx.ran && ctx.deferred_text_edit.is_none();
                self.kbd.space_arm_suppressed = space_suppressed;
                #[cfg(feature = "text-edit")]
                let burst_res = if !pending_actions.is_empty()
                    && matches!(text_kind, TextActionKind::TextKey | TextActionKind::ImeCommit)
                    && !had_non_deferred_ran && ctx.deferred_text_edit.is_none()
                    && !*ctx.drag_cancelled && a11y_fence.is_none() && press_activation.is_none()
                    && !self.commit.dirty && !self.scroll_tell_pending()
                    && !self.commit.is_settling() && ctx.tx.reveals_asked().is_empty()
                    && ctx.tx.cold().is_none_or(|c| c.select.is_none())
                {
                    self.try_run_text_edit_burst_cold(app, action, meta, &mut pending_actions, ctx)
                } else {
                    Err(action)
                };
                #[cfg(not(feature = "text-edit"))]
                let burst_res: Result<(ActionResult, TextActionKind, bool), Action> = Err(action);
                let (res, input, text_kind) = match burst_res {
                    Ok((res, last_kind, burst_input)) => (res, burst_input, last_kind),
                    Err(action) => {
                        let is_primary_repost = matches!(action, Action::PrimaryRepost(_));
                        let res = self.run_action(app, action, press_activation, mods_snapshot, ctx.tx);
                        if is_primary_repost && !self.frame.queue.is_empty() {
                            for item in std::mem::take(&mut self.frame.queue).into_deque().into_iter().rev() {
                                pending_actions.push_front(item);
                            }
                        }
                        (res, input, text_kind)
                    }
                };
                self.record_action_result(res, input, true, ctx, #[cfg(debug_assertions)] checks);
                if !*ctx.ran && !*ctx.ran_layout && !res.retained_only
                    && ctx.tx.cold().is_some_and(|c| c.focus_to.is_some())
                    && self.focus_mounted_ask(app, ctx.tx) && input
                { *ctx.why |= CommitWhy::INPUT; }
                ctx.deferred_text_edit = if text_kind == TextActionKind::None {
                    None
                } else {
                    self.next_deferred_text_edit_cold(app, ctx, text_kind, had_non_deferred_ran, res)
                };
            }
            if self.commit.panic.caught_in_frame() { break; }
            if (self.has_raw_touch_replay() || self.pointer.cancel_pointer_seq != ctx.cancel_seq
                || ctx.tx.cold().is_some_and(|c| {
                    !c.pick_reads.is_empty() || !c.highlight_reads.is_empty()
                        || !c.gpu_resource_reads.is_empty() || c.cancel_pointer
                        || c.handoff_drag_out.is_some() || c.start_drag_out.is_some()
                }))
                && self.finish_action_post_cold(app, ctx, &mut pending_actions)
            {
                break;
            }
        }
        if self.commit.panic.caught_in_frame() {
            self.kbd.modifier_keys.clear_pending();
        }
        self.recycle_action_deque(pending_actions);
    }

    #[inline(never)]
    fn begin_wheel_drain_batch(&mut self, pending_actions: &VecDeque<Queued>) {
        self.scroll.begin_wheel_drain(pending_actions.iter().map(|q| &q.action));
    }

    #[cold] #[inline(never)]
    fn latch_paste_requests_cold(&mut self, tx: &mut Tx) { self.latch_paste_requests(tx); }

    #[cold] #[inline(never)]
    fn buffer_paste_queued_cold(&mut self, mut queued: Queued, pending_actions: &mut VecDeque<Queued>) {
        queued.mods_snapshot.get_or_insert(ModifiersSnapshot {
            mods: self.kbd.held_mods, key_modifier_state: self.kbd.key_modifier_state,
        });
        if let Some(flushed) = self.edit.paste_queue.buffer_or_overflow(queued) {
            for item in flushed.into_iter().rev() { pending_actions.push_front(item); }
        }
    }

    #[cold] #[inline(never)]
    fn verify_a11y_fence_cold(&self, fence: crate::runtime::semantic::QueuedActionFence) -> bool {
        self.verify_queued_a11y_fence(fence)
    }

    #[inline(never)]
    fn latch_routed_action(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) {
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

    #[inline(never)]
    fn flush_route_commit(&mut self, app: &mut dyn AppDriver, ctx: &mut DrainCtx<'_>, flags: RouteCommitFlags) {
        if ctx.deferred_text_edit.is_some_and(|t| {
            !flags.split && !flags.dirty && !flags.retained_routed
                && ctx.tx.reveals_asked().is_empty() && ctx.tx.cold().is_none_or(|c| c.select.is_none())
                && !self.commit.is_settling() && !self.kbd.armed_space.is_held()
                && self.kbd.focus_request.is_none() && self.kbd.pending_focus_step.is_none()
                && t.matches(self) && t.allows(flags.text_kind)
        }) {
            return;
        }
        if flags.split {
            let deferred = EndOfFrameRequests::take_from(ctx.tx);
            self.latch_requests(app, ctx.tx);
            deferred.restore_into(ctx.tx);
        }
        if *ctx.ran || flags.dirty || flags.retained_routed {
            if flags.retained_routed && !*ctx.ran && !flags.dirty
                && !self.commit.is_settling() && !*ctx.ran_layout
            {
                self.commit.set_state_unchanged(self.commit.commits > 0);
            }
            if flags.retained_routed { *ctx.why |= CommitWhy::RETAINED; }
            self.capture_flights_from_tx(ctx.tx);
            match self.commit.pending_settle() {
                commit::PendingSettle::PinBottom => ctx.tx.settle(),
                commit::PendingSettle::KeepScroll => {
                    ctx.tx.commit = ctx.tx.commit.merge(Commit::SettleKeepScroll)
                }
                commit::PendingSettle::None => {}
            }
            let other_work = *ctx.ran || self.commit.dirty || self.commit.relayout
                || self.commit.is_settling() || flags.retained_routed;
            let saved_scroll_tell_tx = (ctx.tx.commit, ctx.tx.preserve_scroll_slack);
            let snapped_scroll_tell =
                super::step::apply_pure_deferred_scroll_tell(ctx.tx, flags.scroll_tell, other_work);
            self.settled |= ctx.tx.commit.lands();
            #[cfg(debug_assertions)]
            if *ctx.ran_other || flags.dirty || *ctx.ran_layout { self.frame.clear_live_check(); }
            self.capture_highlight_read_anchors(ctx.tx);
            self.capture_keeps(ctx.tx);
            ctx.tx.unprompted = self.motion.motion_needs_cause()
                && *ctx.why & CommitWhy::INPUT == 0 && !ctx.tx.asked_motion;
            if flags.split && ctx.tx.unprompted { ctx.tx.commit = ctx.tx.commit.without_input(); }
            if flags.routed { *ctx.why |= CommitWhy::ROUTE; }
            if flags.dirty { *ctx.why |= CommitWhy::DIRTY; }
            if flags.scroll_tell {
                if other_work {
                    self.scroll.tell_followups = 0;
                } else {
                    self.scroll.tell_followups &= !super::motion::SCROLL_TELL_PENDING;
                    self.count_layout_echo(true, false);
                }
            }
            self.commit_for(app, ctx.tx, std::mem::take(ctx.why));
            if snapped_scroll_tell {
                (ctx.tx.commit, ctx.tx.preserve_scroll_slack) = saved_scroll_tell_tx;
            }
            #[cfg(debug_assertions)]
            {
                let check = self.frame.take_live_check();
                self.compare_live_check(check);
                *ctx.ran_other = false;
            }
            self.apply_keeps(app);
            self.finish_deferred_field_menu(app, ctx.tx, None);
            self.finish_deferred_popup_menu(app, ctx.tx, None);
            self.take_pending_reveals(ctx.tx);
            *ctx.ran = false;
        }
        if flags.split {
            self.finish_scroll_requests(app, ctx.tx, false);
            ctx.tx.commit = Commit::Animate;
            ctx.tx.unprompted = false;
            ctx.tx.asked_motion = false;
            ctx.tx.clear_commit_asks();
            ctx.tx.motion = None;
            ctx.tx.color_motion = None;
            ctx.tx.follow_edge = false;
            *ctx.ran_layout = false;
        } else if !ctx.tx.reveals_asked().is_empty() {
            // `ctx.tx` is disjoint from `self` and `release_stick_bottoms` never touches `tx`;
            // borrow `scroll_releases` directly (as in `commit.rs`) instead of cloning, keeping
            // keys intact for the main commit and `finish_scroll_requests`.
            let released = match ctx.tx.cold() {
                Some(cold) if !cold.scroll_releases.is_empty() => {
                    self.release_stick_bottoms(&cold.scroll_releases)
                }
                _ => Vec::new(),
            };
            self.drop_scroll_holds();
            for r in ctx.tx.take_cold(|cold| &mut cold.scroll_to) {
                self.reveal_row(app, &r, ctx.tx.commit.snaps(), &released);
            }
        }
        ctx.deferred_text_edit = None;
    }

    #[cold] #[inline(never)]
    fn apply_pending_select_cold(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) {
        if let Some(request) = tx.take_cold(|cold| &mut cold.select) {
            let from_change = tx.take_cold(|cold| &mut cold.select_from_change);
            self.apply_select_request(app, request, from_change);
        }
    }

    #[inline(never)]
    fn run_observer_action(
        &mut self, app: &mut dyn AppDriver, action: Action, meta: ActionMeta, ctx: &mut DrainCtx<'_>,
    ) {
        if matches!(
            action,
            Action::Layout(..) | Action::ScreenLayout(..) | Action::LayoutBounds(..) | Action::DrawnLayout(_, _, false)
                | Action::VisibleRows(..) | Action::FullyVisibleRows(..) | Action::VisibleRowsDetail(..)
        ) {
            *ctx.ran_layout |= self
                .run_action(app, action, meta.press_activation, meta.mods_snapshot, ctx.tx).ran;
            ctx.deferred_text_edit = None;
            return;
        }
        #[cfg(debug_assertions)] let checks = self.frame.live_checks();
        self.kbd.space_arm_suppressed = meta.space_suppressed;
        let res = self.run_action(app, action, meta.press_activation, meta.mods_snapshot, ctx.tx);
        self.record_action_result(res, meta.input, false, ctx, #[cfg(debug_assertions)] checks);
        ctx.deferred_text_edit = None;
    }

    #[cold] #[inline(never)]
    fn defer_modifier_releases_cold(&mut self, pending_actions: &mut VecDeque<Queued>) {
        self.kbd.set_defer_modifier_releases(
            input::modifier_keys::upcoming_physical_releases(pending_actions.make_contiguous()),
        );
    }

    #[cfg(feature = "text-edit")] #[inline(never)]
    fn try_run_text_edit_burst_cold(
        &mut self, app: &mut dyn AppDriver, action: Action, meta: ActionMeta,
        pending_actions: &mut VecDeque<Queued>, ctx: &mut DrainCtx<'_>,
    ) -> Result<(ActionResult, TextActionKind, bool), Action> {
        let mut input_out = meta.input;
        self.try_run_exclusive_text_edit_burst(
            app, action, meta.at, meta.input, meta.space_suppressed, meta.mods_snapshot,
            meta.ext_mod, pending_actions, ctx.tx, &mut input_out,
        )
        .map(|(res, last_kind)| (res, last_kind, input_out))
    }

    #[inline]
    fn record_action_result(
        &mut self, res: ActionResult, input: bool, mark_handler: bool, ctx: &mut DrainCtx<'_>,
        #[cfg(debug_assertions)] checks: u64,
    ) {
        if res.ran { self.commit.note_state_mutated(); } else if res.retained_only { self.commit.note_retained_state_mutated(); }
        self.kbd.space_arm_suppressed = false;
        #[cfg(debug_assertions)] let non_live = res.ran && checks == self.frame.live_checks();
        #[cfg(not(debug_assertions))] let non_live = res.ran;
        #[cfg(debug_assertions)] { *ctx.ran_other |= non_live; }
        if mark_handler { *ctx.handler_ran |= non_live; }
        *ctx.ran |= res.ran;
        *ctx.ran_shared |= res.shared;
        if res.ran { *ctx.why |= if input { CommitWhy::INPUT } else { CommitWhy::DIRTY }; }
        else if res.retained_only && input { *ctx.why |= CommitWhy::INPUT; }
    }

    #[inline(never)]
    fn next_deferred_text_edit_cold(
        &self, app: &dyn AppDriver, ctx: &DrainCtx<'_>, kind: TextActionKind,
        had_non_deferred_ran: bool, res: ActionResult,
    ) -> Option<DeferredTextEdit> {
        self.next_deferred_text_edit(
            app, ctx.deferred_text_edit, kind, had_non_deferred_ran, res, ctx.tx,
        )
    }

    #[cold] #[inline(never)]
    fn finish_action_post_cold(
        &mut self, app: &mut dyn AppDriver, ctx: &mut DrainCtx<'_>, pending_actions: &mut VecDeque<Queued>,
    ) -> bool {
        if self.has_raw_touch_replay() {
            ctx.deferred_text_edit = None;
            self.flush_raw_touch_replay(
                app, ctx.tx, ctx.ran, ctx.ran_shared, ctx.why, ctx.handler_ran, ctx.drag_cancelled,
                #[cfg(debug_assertions)] ctx.ran_other,
            );
            if self.commit.panic.caught_in_frame() { return true; }
            if self.pointer.cancel_pointer_seq != ctx.cancel_seq {
                self.retain_cancelled_gestures_cold(&mut ctx.cancel_seq, pending_actions);
            }
        }
        if self.run_pick_reads(app, ctx.tx) { ctx.deferred_text_edit = None; }
        if self.commit.panic.caught_in_frame() { return true; }
        if ctx.tx.cold().is_some_and(|c| c.cancel_pointer || c.handoff_drag_out.is_some() || c.start_drag_out.is_some()) {
            ctx.deferred_text_edit = None;
        }
        let cancelled = self.flush_cancel_pointer(
            app, ctx.tx, ctx.ran, ctx.ran_shared, ctx.why, ctx.handler_ran,
            #[cfg(debug_assertions)] ctx.ran_other,
        );
        *ctx.drag_cancelled |= cancelled;
        if self.commit.panic.caught_in_frame() { return true; }
        if self.pointer.cancel_pointer_seq != ctx.cancel_seq {
            self.retain_cancelled_gestures_cold(&mut ctx.cancel_seq, pending_actions);
        }
        false
    }

    #[cold] #[inline(never)]
    fn retain_cancelled_gestures_cold(&mut self, cancel_seq: &mut u64, pending_actions: &mut VecDeque<Queued>) {
        *cancel_seq = self.pointer.cancel_pointer_seq;
        let mut unended = self.pointer.cancelled_gesture_owners.take();
        pending_actions.retain_mut(|q| match &mut q.action {
            Action::Gesture(chain, g) => g.retain_after_cancel(chain, unended.as_deref_mut()),
            _ => true,
        });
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
                                || !cold.scoped_pointers.is_empty()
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
                if c.tx.cold().is_some_and(|cold| !cold.scoped_pointers.is_empty()) {
                    let (did_run, did_shared) = c.rt.run_scoped_pointers(c.app, c.tx);
                    if did_run {
                        *c.ran = true;
                        *c.ran_shared |= did_shared;
                        *c.handler_ran = true;
                        *c.why |= CommitWhy::INPUT;
                    }
                }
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
                    c.rt.enqueue_drag_actions();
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
