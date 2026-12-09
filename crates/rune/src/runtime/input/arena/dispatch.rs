//! Runtime hit-chain dispatch, coordinate mapping, virtual-clock timer stepping, and cancellation
//! for [`super::GestureArena`] (`El::on_gesture_arena`, `El::on_gesture_arena_any`,
//! `El::on_gesture_arena_handler`).

use std::ops::Range;

use crate::Tx;
use crate::input::canvas_input::{GestureArenaFn, GestureArenaSpec};
use crate::runtime::input::action::Action;
use crate::runtime::input::capture;
use crate::runtime::{AppDriver, RuntimeCore, ViewDriver};

use super::{
    ArenaDecision, ArenaEvent, ArenaMemberId, ArenaMemberStatus, ArenaOutput, ArenaPointerEvent,
    ArenaState, GestureArena, RecognizerOutput,
};

/// Synthetic contact identifier used for mouse and pen primary presses so they never collide with
/// platform touch finger identifiers.
pub(in crate::runtime) const MOUSE_CONTACT_ID: u64 = u64::MAX;

/// A queued [`ArenaOutput`] routed to a single element's `on_gesture_arena` handler inside
/// `frame()` via [`Action::GestureArena`].
pub(in crate::runtime) struct GestureArenaAction {
    pub(in crate::runtime) path: String,
    pub(in crate::runtime) output: ArenaOutput,
    pub(in crate::runtime) fallback: GestureArenaFn,
    pub(in crate::runtime) seq: u64,
    pub(in crate::runtime) cancelled: bool,
}

#[inline]
fn is_cancelled_output(output: RecognizerOutput) -> bool {
    matches!(
        output,
        RecognizerOutput::Pan { cancelled: true, .. }
            | RecognizerOutput::Pinch { cancelled: true, .. }
            | RecognizerOutput::Rotate { cancelled: true, .. }
    )
}

struct ArenaParticipant {
    path: String,
    members: Range<u32>,
    handler: GestureArenaFn,
    last_window: (f32, f32),
    last_local: [f32; 2],
}

impl ArenaParticipant {
    #[inline]
    fn owns(&self, id: ArenaMemberId) -> bool {
        self.members.contains(&id.raw())
    }

    #[inline]
    fn has_status(&self, arena: &GestureArena, status: ArenaMemberStatus) -> bool {
        (self.members.start..self.members.end)
            .any(|raw| arena.member_status(ArenaMemberId(raw)) == Some(status))
    }

    #[inline]
    fn is_active(&self, arena: &GestureArena) -> bool {
        self.has_status(arena, ArenaMemberStatus::Pending)
            || self.has_status(arena, ArenaMemberStatus::Accepted)
    }
}

struct ActiveArena {
    seq: u64,
    arena: GestureArena,
    participants: Vec<ArenaParticipant>,
    /// Whether this arena began from touchscreen input (`true`) or mouse/pen (`false`).
    from_touch: bool,
    /// Whether an arena member accepted for the current gesture and legacy dispatch is suppressed.
    legacy_suppressed: bool,
    /// Offset (`runtime_clock - first_touch_time`) mapping touch event timestamps onto Rune's
    /// virtual/wall runtime clock so [`GestureArena::next_deadline`] aligns with `Runtime::clock`.
    touch_time_offset: Option<f64>,
    /// Members that held the arena open (`wants_hold()`) when a new press joined a `Held` arena.
    /// If a non-holder wins (e.g. an earlier tap committing because a second press turned into a
    /// drag), the earlier tap delivers without cancelling the new press's legacy scroll.
    held_contenders: Vec<ArenaMemberId>,
    /// Mouse press activation verdict carried to queued [`Action::GestureArena`] entries.
    activation: Option<crate::PressActivation>,
}

impl ActiveArena {
    #[inline]
    fn holding_members(&self) -> Vec<ArenaMemberId> {
        self.arena
            .entries
            .iter()
            .filter(|e| e.status == ArenaMemberStatus::Pending && e.member.wants_hold())
            .map(|e| e.id)
            .collect()
    }

    #[inline]
    fn map_time(&mut self, time: f64, touch: bool, fallback_clock: f64) -> f64 {
        if !touch {
            return if time.is_finite() { time } else { fallback_clock };
        }
        if !time.is_finite() {
            return fallback_clock;
        }
        let offset = *self.touch_time_offset.get_or_insert_with(|| fallback_clock - time);
        let mapped = time + offset;
        if mapped.is_finite() { mapped } else { fallback_clock }
    }

    #[inline]
    fn is_finished(&self) -> bool {
        let state = self.arena.state();
        if state == ArenaState::Resolved && self.arena.winners().is_empty() {
            return true;
        }
        self.arena.contacts().is_empty() && !self.arena.is_held() && state == ArenaState::Resolved
    }
}

/// Per-window active [`GestureArena`] session state stored on [`capture::PointerState`].
#[derive(Default)]
pub(in crate::runtime) struct GestureArenaState {
    active: Option<Box<ActiveArena>>,
    seq: u64,
    cancelled_through_seq: u64,
}

impl GestureArenaState {
    #[inline]
    pub(in crate::runtime) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    #[inline]
    pub(in crate::runtime) fn next_deadline(&self) -> Option<f64> {
        self.active.as_deref().and_then(|a| a.arena.next_deadline())
    }

    #[inline]
    pub(in crate::runtime) fn has_mouse_contact(&self) -> bool {
        self.active
            .as_deref()
            .is_some_and(|a| a.arena.contacts().get(MOUSE_CONTACT_ID).is_some())
    }

    #[inline]
    pub(in crate::runtime) fn has_touch_contact(&self) -> bool {
        self.active
            .as_deref()
            .is_some_and(|a| a.arena.contacts().contacts().iter().any(|c| c.id != MOUSE_CONTACT_ID))
    }

    #[inline]
    pub(in crate::runtime) fn has_contact(&self, id: u64) -> bool {
        self.active.as_deref().is_some_and(|a| a.arena.contacts().get(id).is_some())
    }

    #[inline]
    pub(in crate::runtime) fn window_moved(&mut self, dx: f32, dy: f32) {
        if let Some(active) = self.active.as_deref_mut() {
            for p in &mut active.participants {
                p.last_window = (p.last_window.0 - dx, p.last_window.1 - dy);
            }
        }
    }

    #[inline]
    pub(in crate::runtime) fn rebind_path(&mut self, old: &str, next: &str) {
        if let Some(active) = self.active.as_deref_mut() {
            for p in &mut active.participants {
                if p.path == old {
                    p.path = next.to_owned();
                }
            }
        }
    }

    /// Suppresses any remaining non-cancelled queued outputs from active or earlier arenas after
    /// an in-frame `Tx::cancel_pointer()`.
    #[inline]
    pub(in crate::runtime) fn mark_cancelled_through(&mut self) {
        self.cancelled_through_seq = self.seq;
    }

    /// Drops arena state silently when a playground stage swaps views.
    #[inline]
    pub(in crate::runtime) fn clear(&mut self) {
        self.active = None;
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        if self.seq == 0 {
            self.seq = 1;
        }
        self.seq
    }
}

impl capture::PointerState {
    /// Next wake deadline on the runtime clock for an active [`GestureArena`], or `None` when idle.
    #[inline]
    pub(in crate::runtime) fn gesture_arena_deadline(&self) -> Option<f64> {
        self.gesture_arena.next_deadline()
    }

    /// Suppresses any remaining non-cancelled queued arena outputs after an in-frame
    /// `Tx::cancel_pointer()`.
    #[inline]
    pub(in crate::runtime) fn mark_gesture_arena_cancelled_through(&mut self) {
        self.gesture_arena.mark_cancelled_through();
    }
}

impl RuntimeCore {
    #[inline]
    fn arena_node_geometry_ready(&self, i: usize) -> bool {
        self.tree.built || self.tree.built_ids.get(i) == Some(&self.tree.nodes[i].id)
    }

    fn arena_node_visible(&self, mut i: usize) -> bool {
        let r = self.tree.nodes[i].target;
        if !(r[2] > r[0] && r[3] > r[1]) {
            return false;
        }
        if self.tree.built && self.paint.inh_scratch.get(i).is_some_and(|h| h.anchor_hidden()) {
            return false;
        }
        loop {
            let n = &self.tree.nodes[i];
            if n.vis.opacity <= 0.001 {
                return false;
            }
            let Some(p) = n.parent() else { return true };
            i = p;
        }
    }

    fn live_gesture_arena_handler(&self, path: &str) -> Option<(usize, GestureArenaFn)> {
        let i = self.live_index(path)?;
        if !self.allowed(i) || self.node_disabled(i) || !self.arena_node_visible(i) {
            return None;
        }
        let spec = self.tree.nodes[i].handlers.gestures.as_deref()?.gesture_arena.as_deref()?;
        Some((i, spec.handler.clone()))
    }

    fn gesture_arena_chain(&self, x: f32, y: f32) -> Vec<(usize, String, GestureArenaSpec)> {
        let mut chain = Vec::new();
        let mut at = self.raw_chain_start(x, y);
        while let Some(i) = at {
            if self.subtree_exiting(i) || !self.allowed(i) {
                break;
            }
            let n = &self.tree.nodes[i];
            if !self.node_disabled(i)
                && self.arena_node_visible(i)
                && let Some(spec) =
                    n.handlers.gestures.as_deref().and_then(|g| g.gesture_arena.as_deref())
            {
                chain.push((i, n.path.to_string(), spec.clone()));
            }
            at = n.parent();
        }
        chain
    }

    fn map_output_pos(&self, p: &mut ArenaParticipant, pos: (f32, f32)) -> (f32, f32) {
        if let Some(i) = self.live_index(&p.path)
            && self.arena_node_geometry_ready(i)
        {
            let local = self.to_local(i, pos.0, pos.1);
            p.last_window = pos;
            p.last_local = local;
            return (local[0], local[1]);
        }
        (
            p.last_local[0] + (pos.0 - p.last_window.0),
            p.last_local[1] + (pos.1 - p.last_window.1),
        )
    }

    fn map_recognizer_output(
        &self,
        p: &mut ArenaParticipant,
        output: RecognizerOutput,
    ) -> RecognizerOutput {
        match output {
            RecognizerOutput::Tap { pos, time } => {
                RecognizerOutput::Tap { pos: self.map_output_pos(p, pos), time }
            }
            RecognizerOutput::DoubleTap { pos, time } => {
                RecognizerOutput::DoubleTap { pos: self.map_output_pos(p, pos), time }
            }
            RecognizerOutput::LongPress { pos, time } => {
                RecognizerOutput::LongPress { pos: self.map_output_pos(p, pos), time }
            }
            RecognizerOutput::Pan { phase, pos, dx, dy, total_dx, total_dy, time, cancelled } => {
                RecognizerOutput::Pan {
                    phase,
                    pos: self.map_output_pos(p, pos),
                    dx,
                    dy,
                    total_dx,
                    total_dy,
                    time,
                    cancelled,
                }
            }
            RecognizerOutput::Pinch { phase, mid, delta, contact_count, time, cancelled } => {
                RecognizerOutput::Pinch {
                    phase,
                    mid: self.map_output_pos(p, mid),
                    delta,
                    contact_count,
                    time,
                    cancelled,
                }
            }
            RecognizerOutput::Rotate { phase, mid, degrees, contact_count, time, cancelled } => {
                RecognizerOutput::Rotate {
                    phase,
                    mid: self.map_output_pos(p, mid),
                    degrees,
                    contact_count,
                    time,
                    cancelled,
                }
            }
        }
    }

    fn queue_arena_outputs(
        &mut self,
        active: &mut ActiveArena,
        outputs: Vec<ArenaOutput>,
        force_cancelled: bool,
    ) {
        let seq = active.seq;
        let activation = active.activation;
        for out in outputs {
            let Some(p) = active.participants.iter_mut().find(|p| p.owns(out.member)) else {
                continue;
            };
            let mapped = self.map_recognizer_output(p, out.output);
            let cancelled = force_cancelled || is_cancelled_output(mapped);
            self.frame.queue.push_press(
                Action::GestureArena(GestureArenaAction {
                    path: p.path.clone(),
                    output: ArenaOutput { member: out.member, output: mapped },
                    fallback: p.handler.clone(),
                    seq,
                    cancelled,
                }),
                activation,
            );
        }
    }

    /// Cancels competing legacy single-pointer and touch gesture state (`TouchState`, held press,
    /// drag, scroll pan, long-press, titlebar drag, text selection) once an arena member accepts,
    /// without disturbing the active [`GestureArena`] itself or unrelated raw `on_touch` contacts.
    fn cancel_legacy_for_arena(&mut self, app: &dyn ViewDriver) {
        let touch_effects = self.pointer.touch.state_mut().cancel_all();
        let had_touch_effects = !touch_effects.is_empty();
        if had_touch_effects {
            self.apply_touch_effects(app, touch_effects);
        }
        // Always cancel legacy single-pointer / drag / long-press / titlebar state without calling
        // `pointer_leave` or clearing live mouse button bits while a mouse arena gesture is held.
        self.cancel_touch_hold();
        self.cancel_long_press();
        self.host.titlebar.clear();
        self.pointer.autoscroll_cancel();
        self.cancel_drag();
        self.drop_drag_out_request();
        self.edit.clear_input_click();
        self.drop_press();
        self.pointer.clear_press_clicks();
        self.pointer.gesture_owners.clear();
    }

    fn flush_held_arena(&mut self, mut active: Box<ActiveArena>) {
        let out = if let Some(deadline) = active.arena.next_deadline() {
            active.arena.advance_clock(deadline)
        } else {
            active.arena.cancel()
        };
        let force_cancelled = active.arena.winners().is_empty();
        self.queue_arena_outputs(&mut active, out, force_cancelled);
    }

    fn build_active_arena(
        &mut self,
        chain: Vec<(usize, String, GestureArenaSpec)>,
        pos: (f32, f32),
        touch: bool,
        activation: Option<crate::PressActivation>,
    ) -> Option<Box<ActiveArena>> {
        if chain.is_empty() {
            return None;
        }
        let mut arena = GestureArena::new();
        let mut participants = Vec::with_capacity(chain.len());
        for (i, path, spec) in chain {
            let start = arena.member_count() as u32;
            (spec.setup)(&mut arena);
            let end = arena.member_count() as u32;
            if end > start {
                let local = self.to_local(i, pos.0, pos.1);
                participants.push(ArenaParticipant {
                    path,
                    members: start..end,
                    handler: spec.handler,
                    last_window: pos,
                    last_local: local,
                });
            }
        }
        if participants.is_empty() {
            return None;
        }
        let seq = self.pointer.gesture_arena.next_seq();
        Some(Box::new(ActiveArena {
            seq,
            arena,
            participants,
            from_touch: touch,
            legacy_suppressed: false,
            touch_time_offset: None,
            held_contenders: Vec::new(),
            activation,
        }))
    }

    /// Feeds a primary mouse/pen or touch `Down` into an existing held/active arena or creates a
    /// new shared hit-chain arena. Returns `true` when the arena accepted and suppressed legacy
    /// dispatch for this press.
    pub(in crate::runtime) fn arena_pointer_down(
        &mut self,
        app: &dyn ViewDriver,
        contact_id: u64,
        pos: (f32, f32),
        time: f64,
        touch: bool,
        activation: Option<crate::PressActivation>,
    ) -> bool {
        let now_clock = self.now_clock();
        if let Some(mut active) = self.pointer.gesture_arena.active.take() {
            if !active.arena.contacts().is_empty() {
                // Active contacts are currently down.
                if active.from_touch == touch {
                    // Recover cleanly if a lost release left the same contact id down.
                    if active.arena.contacts().get(contact_id).is_some() {
                        if !touch {
                            let out = active.arena.cancel();
                            self.queue_arena_outputs(&mut active, out, true);
                        } else {
                            let ev_time = active.map_time(time, true, now_clock);
                            let out = active.arena.dispatch(ArenaEvent::Pointer(
                                ArenaPointerEvent::cancel(contact_id, pos, ev_time).with_touch(true),
                            ));
                            self.queue_arena_outputs(&mut active, out, true);
                            if !active.is_finished() {
                                return self.step_existing_arena_event(
                                    app,
                                    active,
                                    ArenaPointerEvent::down(contact_id, pos, ev_time).with_touch(true),
                                );
                            }
                        }
                    } else {
                        // Additional simultaneous touch finger joins the live arena.
                        let ev_time = active.map_time(time, touch, now_clock);
                        return self.step_existing_arena_event(
                            app,
                            active,
                            ArenaPointerEvent::down(contact_id, pos, ev_time).with_touch(touch),
                        );
                    }
                } else {
                    // Input modality switched while a stale contact was active: cancel the old arena.
                    let out = active.arena.cancel();
                    self.queue_arena_outputs(&mut active, out, true);
                }
            } else if active.arena.state() == ArenaState::Held && active.from_touch == touch {
                // A held arena (e.g. awaiting a second tap) receives this press if the hit chain
                // overlaps any currently-pending participant.
                let chain = self.gesture_arena_chain(pos.0, pos.1);
                let overlaps = active.participants.iter().any(|p| {
                    p.has_status(&active.arena, ArenaMemberStatus::Pending)
                        && chain.iter().any(|(_, path, _)| path == &p.path)
                });
                if overlaps {
                    let holders = active.holding_members();
                    active.held_contenders = holders;
                    active.activation = activation;
                    let ev_time = active.map_time(time, touch, now_clock);
                    let out = active.arena.dispatch(ArenaEvent::Pointer(
                        ArenaPointerEvent::down(contact_id, pos, ev_time).with_touch(touch),
                    ));
                    self.queue_arena_outputs(&mut active, out, false);
                    let holder_won = active
                        .held_contenders
                        .iter()
                        .any(|id| active.arena.winners().contains(id));
                    if active.arena.state() == ArenaState::Resolved {
                        if holder_won {
                            // E.g. DoubleTapRecognizer::with_accept_on_second_down(true) won on Down.
                            active.legacy_suppressed = true;
                            self.cancel_legacy_for_arena(app);
                            if !active.is_finished() {
                                self.pointer.gesture_arena.active = Some(active);
                            }
                            return true;
                        }
                        // Tap 1 committed (or all rejected) because this Down was outside multi-tap
                        // slop or past deadline; start a fresh arena for this new press.
                        return self.start_fresh_arena_down(
                            app,
                            chain,
                            contact_id,
                            pos,
                            time,
                            touch,
                            activation,
                            now_clock,
                        );
                    }
                    self.pointer.gesture_arena.active = Some(active);
                    return false;
                }
                self.flush_held_arena(active);
                return self.start_fresh_arena_down(
                    app,
                    chain,
                    contact_id,
                    pos,
                    time,
                    touch,
                    activation,
                    now_clock,
                );
            } else if active.arena.state() == ArenaState::Held {
                // Modality changed while held: flush the held arena before starting fresh.
                self.flush_held_arena(active);
            } else {
                let out = active.arena.cancel();
                self.queue_arena_outputs(&mut active, out, true);
            }
        }
        let chain = self.gesture_arena_chain(pos.0, pos.1);
        self.start_fresh_arena_down(app, chain, contact_id, pos, time, touch, activation, now_clock)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_fresh_arena_down(
        &mut self,
        app: &dyn ViewDriver,
        chain: Vec<(usize, String, GestureArenaSpec)>,
        contact_id: u64,
        pos: (f32, f32),
        time: f64,
        touch: bool,
        activation: Option<crate::PressActivation>,
        now_clock: f64,
    ) -> bool {
        let Some(mut active) = self.build_active_arena(chain, pos, touch, activation) else {
            return false;
        };
        let ev_time = active.map_time(time, touch, now_clock);
        self.step_existing_arena_event(
            app,
            active,
            ArenaPointerEvent::down(contact_id, pos, ev_time).with_touch(touch),
        )
    }

    /// Feeds a contact `Move` into the active arena. Returns `true` when legacy dispatch should be
    /// suppressed.
    pub(in crate::runtime) fn arena_pointer_move(
        &mut self,
        app: &dyn ViewDriver,
        contact_id: u64,
        pos: (f32, f32),
        time: f64,
        touch: bool,
    ) -> bool {
        let Some(mut active) = self.pointer.gesture_arena.active.take() else {
            return false;
        };
        let now_clock = self.now_clock();
        let ev_time = active.map_time(time, touch, now_clock);
        self.step_existing_arena_event(
            app,
            active,
            ArenaPointerEvent::move_to(contact_id, pos, ev_time).with_touch(touch),
        )
    }

    /// Feeds a contact `Up` or `Cancel` into the active arena. Returns `true` when legacy dispatch
    /// should be suppressed.
    pub(in crate::runtime) fn arena_pointer_up(
        &mut self,
        app: &dyn ViewDriver,
        contact_id: u64,
        pos: (f32, f32),
        time: f64,
        touch: bool,
        cancelled: bool,
    ) -> bool {
        let Some(mut active) = self.pointer.gesture_arena.active.take() else {
            return false;
        };
        let now_clock = self.now_clock();
        let ev_time = active.map_time(time, touch, now_clock);
        let ev = if cancelled {
            ArenaPointerEvent::cancel(contact_id, pos, ev_time).with_touch(touch)
        } else {
            ArenaPointerEvent::up(contact_id, pos, ev_time).with_touch(touch)
        };
        self.step_existing_arena_event(app, active, ev)
    }

    fn step_existing_arena_event(
        &mut self,
        app: &dyn ViewDriver,
        mut active: Box<ActiveArena>,
        ev: ArenaPointerEvent,
    ) -> bool {
        let had_winners = !active.arena.winners().is_empty();
        let out = active.arena.dispatch(ArenaEvent::Pointer(ev));
        let force_cancelled = ev.kind == super::ArenaPointerKind::Cancel;
        self.queue_arena_outputs(&mut active, out, force_cancelled);

        let newly_accepted = !had_winners && !active.arena.winners().is_empty();
        if newly_accepted {
            if !active.held_contenders.is_empty()
                && !active.held_contenders.iter().any(|id| active.arena.winners().contains(id))
            {
                // A held contender (e.g. DoubleTapRecognizer) rejected a second press that turned
                // into a drag, promoting the prior tap; keep legacy dispatch alive for this drag.
                if active.arena.state() == ArenaState::Resolved {
                    // Deliberately drop `active` without restoring `self.pointer.gesture_arena.active`:
                    // the earlier tap already resolved and queued its output, so keeping it alive while
                    // the new press is still down would intercept that press's legacy drag/scroll.
                    return false;
                }
            } else {
                active.legacy_suppressed = true;
                self.cancel_legacy_for_arena(app);
            }
        }

        let suppress = active.legacy_suppressed;
        if !active.is_finished() {
            self.pointer.gesture_arena.active = Some(active);
        }
        suppress
    }

    /// Advances active [`GestureArena`] virtual-clock timers to `self.clock`, queuing any outputs
    /// (such as long-press activation or exclusive single-tap commitment on double-tap timeout)
    /// and cancelling competing legacy state if a member accepts.
    pub(in crate::runtime) fn fire_gesture_arena_clock(&mut self, app: &dyn ViewDriver) {
        let Some(mut active) = self.pointer.gesture_arena.active.take() else {
            return;
        };
        let had_winners = !active.arena.winners().is_empty();
        let out = active.arena.advance_clock(self.clock);
        self.queue_arena_outputs(&mut active, out, false);
        let newly_accepted = !had_winners && !active.arena.winners().is_empty();
        if newly_accepted {
            // Only suppress live legacy state if contacts are still down (e.g. LongPress fired
            // while holding a finger/button); a Held double-tap expiry has no active contacts.
            if !active.arena.contacts().is_empty() {
                active.legacy_suppressed = true;
                self.cancel_legacy_for_arena(app);
            }
        }
        if !active.is_finished() {
            self.pointer.gesture_arena.active = Some(active);
        }
    }

    /// Cancels any active [`GestureArena`] (on `cancel_pointer` or window blur), queuing any
    /// cancelled stream endings via live or fallback handlers.
    pub(in crate::runtime) fn cancel_gesture_arena(&mut self) {
        let Some(mut active) = self.pointer.gesture_arena.active.take() else {
            return;
        };
        let out = active.arena.blur(self.now_clock());
        self.queue_arena_outputs(&mut active, out, true);
    }

    /// After a commit: refreshes live `on_gesture_arena` handlers and cancels or rejects any
    /// participant that unmounted, started exiting, turned inert or hidden, became disabled, was
    /// occluded by a modal, or dropped its `on_gesture_arena` handler.
    pub(in crate::runtime) fn sync_held_gesture_arena(&mut self, app: &dyn ViewDriver) {
        let Some(mut active) = self.pointer.gesture_arena.active.take() else {
            return;
        };
        let mut cancel_all = false;
        let mut any_live_active = false;
        let mut dead_pending: Vec<ArenaMemberId> = Vec::new();

        for p in &mut active.participants {
            let p_active = p.is_active(&active.arena);
            if let Some((_, fresh)) = self.live_gesture_arena_handler(&p.path) {
                p.handler = fresh;
                if p_active {
                    any_live_active = true;
                }
            } else if p.has_status(&active.arena, ArenaMemberStatus::Accepted) {
                cancel_all = true;
            } else if p.has_status(&active.arena, ArenaMemberStatus::Pending) {
                for raw in p.members.start..p.members.end {
                    let id = ArenaMemberId(raw);
                    if active.arena.member_status(id) == Some(ArenaMemberStatus::Pending) {
                        dead_pending.push(id);
                    }
                }
            }
        }

        if cancel_all || !any_live_active {
            let out = active.arena.cancel();
            self.queue_arena_outputs(&mut active, out, true);
            return;
        }

        let had_winners = !active.arena.winners().is_empty();
        for id in dead_pending {
            let out = active.arena.resolve(id, ArenaDecision::Reject);
            self.queue_arena_outputs(&mut active, out, false);
        }

        let newly_accepted = !had_winners && !active.arena.winners().is_empty();
        if newly_accepted && !active.arena.contacts().is_empty() {
            if !active.held_contenders.is_empty()
                && !active.held_contenders.iter().any(|id| active.arena.winners().contains(id))
            {
                // Rejecting a dead held contender promoted a prior non-holder (e.g. an earlier
                // tap); keep legacy dispatch alive for the live contact and deliberately drop the
                // resolved arena so it does not linger over this press.
                if active.arena.state() == ArenaState::Resolved {
                    return;
                }
            } else {
                active.legacy_suppressed = true;
                self.cancel_legacy_for_arena(app);
            }
        }

        if !active.is_finished() {
            self.pointer.gesture_arena.active = Some(active);
        }
    }

    /// Runs one queued [`GestureArenaAction`] inside the frame's action drain.
    pub(in crate::runtime) fn run_gesture_arena(
        &mut self,
        app: &mut dyn AppDriver,
        action: GestureArenaAction,
        one: &mut Tx,
    ) -> bool {
        if !action.cancelled && action.seq <= self.pointer.gesture_arena.cancelled_through_seq {
            return false;
        }
        if let Some((i, fresh)) = self.live_gesture_arena_handler(&action.path) {
            if self.is_node_local_only(i) {
                one.local_only = true;
            }
            fresh(app.states(), action.output, one);
            return true;
        }
        if action.cancelled {
            if self.path_local_only(&action.path) {
                one.local_only = true;
            }
            (action.fallback)(app.states(), action.output, one);
            return true;
        }
        false
    }
}
