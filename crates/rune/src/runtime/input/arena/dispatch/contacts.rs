//! Route pointer and clock events through the active gesture arena.

use super::{ActiveArena, ArenaParticipant};
use crate::input::canvas_input::GestureArenaSpec;
use crate::runtime::input::arena::{
    ArenaDecision, ArenaEvent, ArenaMemberId, ArenaMemberStatus, ArenaPointerEvent,
    ArenaPointerKind, ArenaState, GestureArena,
};
use crate::runtime::{RuntimeCore, ViewDriver};

impl RuntimeCore {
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
        active.standby = None;
        let out = if let Some(deadline) = active.arena.next_deadline() {
            active.arena.advance_clock(deadline)
        } else {
            active.arena.cancel()
        };
        let force_cancelled = active.arena.winners().is_empty();
        self.queue_arena_outputs(&mut active, out, force_cancelled);
    }

    fn sweep_unheld_active(&mut self, active: &mut ActiveArena) {
        if active.arena.winners().is_empty() && !active.arena.is_held() {
            let out = active.arena.sweep();
            self.queue_arena_outputs(active, out, false);
        }
    }

    fn finish_rejected_held_active(&mut self, active: &mut ActiveArena) {
        for idx in 0..active.held_contenders.len() {
            let id = active.held_contenders[idx];
            if active.arena.member_status(id) == Some(ArenaMemberStatus::Pending) {
                let out = active.arena.resolve(id, ArenaDecision::Reject);
                self.queue_arena_outputs(active, out, false);
            }
        }
        self.sweep_unheld_active(active);
    }

    fn promote_standby(
        &mut self,
        app: &dyn ViewDriver,
        mut standby: Box<ActiveArena>,
        force_cancelled: bool,
        cancel_when_contacts_empty: bool,
    ) -> bool {
        let outputs = std::mem::take(&mut standby.deferred_outputs);
        self.queue_arena_outputs(&mut standby, outputs, force_cancelled);
        if !force_cancelled
            && !standby.arena.winners().is_empty()
            && (cancel_when_contacts_empty || !standby.arena.contacts().is_empty())
        {
            standby.legacy_suppressed = true;
            self.cancel_legacy_for_arena(app);
        }
        let suppress = standby.legacy_suppressed;
        if !standby.is_finished() {
            self.pointer.gesture_arena.active = Some(standby);
        }
        suppress
    }

    fn sync_arena_participants(&self, active: &mut ActiveArena) -> (bool, bool, Vec<ArenaMemberId>) {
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
        (cancel_all, any_live_active, dead_pending)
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
            standby: None,
            deferred_outputs: Vec::new(),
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
                            active.standby = None;
                            let out = active.arena.cancel();
                            self.queue_arena_outputs(&mut active, out, true);
                        } else {
                            let ev_time = active.map_time(time, true, now_clock);
                            let cancel_ev = ArenaPointerEvent::cancel(contact_id, pos, ev_time).with_touch(true);
                            let out = active.arena.dispatch(ArenaEvent::Pointer(cancel_ev));
                            self.queue_arena_outputs(&mut active, out, true);
                            if let Some(standby) = active.standby.as_deref_mut() {
                                let _ = standby.arena.dispatch(ArenaEvent::Pointer(cancel_ev));
                            }
                            if active.arena.contacts().is_empty() {
                                active.standby = None;
                            }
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
                    active.standby = None;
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
                    let down_ev = ArenaPointerEvent::down(contact_id, pos, ev_time).with_touch(touch);
                    let out = active.arena.dispatch(ArenaEvent::Pointer(down_ev));
                    self.queue_arena_outputs(&mut active, out, false);
                    let holder_won = active.any_held_contender_won();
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
                    if !active.held_contenders.is_empty()
                        && let Some(mut standby) = self.build_active_arena(chain, pos, touch, activation)
                    {
                        standby.touch_time_offset = active.touch_time_offset;
                        let s_out = standby.arena.dispatch(ArenaEvent::Pointer(down_ev));
                        standby.deferred_outputs.extend(s_out);
                        let standby_won = !standby.arena.winners().is_empty();
                        let held_pending = active.has_pending_held_contender();
                        if !held_pending || standby_won {
                            if standby_won {
                                self.finish_rejected_held_active(&mut active);
                            } else {
                                self.sweep_unheld_active(&mut active);
                            }
                            return self.promote_standby(app, standby, false, true);
                        }
                        if !standby.is_finished() {
                            active.standby = Some(standby);
                        }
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
        let force_cancelled = ev.kind == ArenaPointerKind::Cancel;
        self.queue_arena_outputs(&mut active, out, force_cancelled);

        let holder_won = active.any_held_contender_won();
        if holder_won {
            active.standby = None;
        } else if let Some(mut standby) = active.standby.take() {
            if force_cancelled && active.arena.contacts().is_empty() {
                // Whole press cancelled: drop standby silently so no ghost outputs emit.
            } else {
                let s_out = standby.arena.dispatch(ArenaEvent::Pointer(ev));
                standby.deferred_outputs.extend(s_out);
                let standby_won = !standby.arena.winners().is_empty();
                let held_pending = active.has_pending_held_contender();
                if !held_pending || standby_won {
                    if standby_won {
                        self.finish_rejected_held_active(&mut active);
                    } else {
                        self.sweep_unheld_active(&mut active);
                    }
                    return self.promote_standby(app, standby, force_cancelled, true);
                }
                if !standby.is_finished() {
                    active.standby = Some(standby);
                }
            }
        }

        let newly_accepted = !had_winners && !active.arena.winners().is_empty();
        if newly_accepted {
            if !active.held_contenders.is_empty() && !holder_won {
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

        let holder_won = active.any_held_contender_won();
        if holder_won {
            active.standby = None;
        } else if let Some(mut standby) = active.standby.take() {
            let s_out = standby.arena.advance_clock(self.clock);
            standby.deferred_outputs.extend(s_out);
            let standby_won = !standby.arena.winners().is_empty();
            let held_pending = active.has_pending_held_contender();
            if !held_pending || standby_won {
                if standby_won {
                    self.finish_rejected_held_active(&mut active);
                } else {
                    self.sweep_unheld_active(&mut active);
                }
                let _ = self.promote_standby(app, standby, false, false);
                return;
            }
            if !standby.is_finished() {
                active.standby = Some(standby);
            }
        }

        let newly_accepted = !had_winners && !active.arena.winners().is_empty();
        if newly_accepted {
            // Only suppress live legacy state if contacts are still down (e.g. LongPress fired
            // while holding a finger/button); a Held double-tap expiry has no active contacts.
            if !active.arena.contacts().is_empty() {
                if !active.held_contenders.is_empty() && !holder_won {
                    if active.arena.state() == ArenaState::Resolved {
                        return;
                    }
                } else {
                    active.legacy_suppressed = true;
                    self.cancel_legacy_for_arena(app);
                }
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
        active.standby = None;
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
        let (cancel_all, any_live_active, dead_pending) = self.sync_arena_participants(&mut active);

        if cancel_all || !any_live_active {
            let standby = active.standby.take();
            let out = active.arena.cancel();
            self.queue_arena_outputs(&mut active, out, true);
            if let Some(mut standby) = standby {
                let (s_cancel, s_live, s_dead) = self.sync_arena_participants(&mut standby);
                if !s_cancel && s_live {
                    for id in s_dead {
                        standby.deferred_outputs.extend(standby.arena.resolve(id, ArenaDecision::Reject));
                    }
                    let _ = self.promote_standby(app, standby, false, false);
                }
            }
            return;
        }

        let had_winners = !active.arena.winners().is_empty();
        for id in dead_pending {
            let out = active.arena.resolve(id, ArenaDecision::Reject);
            self.queue_arena_outputs(&mut active, out, false);
        }

        let holder_won = active.any_held_contender_won();
        if holder_won {
            active.standby = None;
        } else if let Some(mut standby) = active.standby.take() {
            let (s_cancel, s_live, s_dead) = self.sync_arena_participants(&mut standby);
            if !s_cancel && s_live {
                for id in s_dead {
                    standby.deferred_outputs.extend(standby.arena.resolve(id, ArenaDecision::Reject));
                }
                let standby_won = !standby.arena.winners().is_empty();
                let held_pending = active.has_pending_held_contender();
                if !held_pending || standby_won {
                    if standby_won {
                        self.finish_rejected_held_active(&mut active);
                    } else {
                        self.sweep_unheld_active(&mut active);
                    }
                    let _ = self.promote_standby(app, standby, false, false);
                    return;
                }
                if !standby.is_finished() {
                    active.standby = Some(standby);
                }
            }
        }

        let newly_accepted = !had_winners && !active.arena.winners().is_empty();
        if newly_accepted && !active.arena.contacts().is_empty() {
            if !active.held_contenders.is_empty() && !holder_won {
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
}
