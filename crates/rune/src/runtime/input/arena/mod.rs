//! Deterministic, zero-`Instant::now` composable Gesture Arena for pointer and multi-touch
//! disambiguation (`anomalyco/rune#4419`).
//!
//! Existing `El::on_press`, `El::on_drag`, `El::on_long_press`, and simultaneous two-finger
//! handlers remain completely unchanged unless a caller opts into [`GestureArena`].
//!
//! # Lifecycle
//! - Register contending [`ArenaMember`] recognizers with [`GestureArena::add`] or
//!   [`GestureArena::add_with_priority`].
//! - Declare symmetric simultaneous-allowed pairs with [`GestureArena::allow_simultaneous`].
//! - Feed normalized [`ArenaEvent::Pointer`], [`ArenaEvent::Tick`] (via
//!   [`GestureArena::advance_clock`] driven by [`GestureArena::next_deadline`]), and
//!   [`ArenaEvent::Blur`] events stamped on the caller's virtual runtime clock (`f64` seconds).
//! - Use [`GestureArena::hold`] / [`GestureArena::release`] (or member-driven
//!   [`ArenaMember::wants_hold`]) to keep the arena open past pointer-up for exclusive
//!   single-vs-double-tap disambiguation.
//! - Call [`GestureArena::resolve`] to explicitly accept or reject a contender,
//!   [`GestureArena::sweep`] to award victory to the highest-priority survivor once unheld,
//!   [`GestureArena::cancel`] to abort all active members, or [`GestureArena::reset`] to reuse
//!   the same arena for the next gesture sequence.

use std::cmp::Reverse;

mod dispatch;
#[cfg(test)]
mod dispatch_tests;
mod drag;
mod multi;
mod tap;
#[cfg(test)]
mod tests;
mod types;

pub(in crate::runtime) use dispatch::{GestureArenaAction, GestureArenaState, MOUSE_CONTACT_ID};

pub use drag::{LongPressRecognizer, PanAxis, PanRecognizer};
pub use multi::{GestureChannel, GestureDominance, PinchRotateRecognizer};
pub use tap::{DoubleTapRecognizer, RecognizerOutput, TapRecognizer};
use types::sanitize_pos;
pub use types::{
    ArenaContact, ArenaDecision, ArenaEvent, ArenaMember, ArenaMemberId, ArenaMemberStatus,
    ArenaOutput, ArenaPointerEvent, ArenaPointerKind, ArenaResolution, ArenaState, ContactTracker,
    DEFAULT_CLICK_SLOP, DEFAULT_DOUBLE_TAP_INTERVAL, DEFAULT_LONG_PRESS_DELAY, DEFAULT_MIN_SPAN,
    DEFAULT_MULTI_TAP_SLOP, DEFAULT_PAN_SLOP, DEFAULT_ROTATE_SLOP_DEG, DEFAULT_SPAN_SLOP,
    DEFAULT_TAP_SLOP,
};

struct Entry {
    id: ArenaMemberId,
    priority_override: Option<i32>,
    status: ArenaMemberStatus,
    member: Box<dyn ArenaMember>,
}

impl Entry {
    #[inline]
    fn effective_priority(&self) -> i32 {
        self.priority_override
            .unwrap_or_else(|| self.member.priority())
    }
}

/// Composable, deterministic Gesture Arena coordinating competing and simultaneous recognizers
/// across arbitrarily many simultaneous pointer/touch contacts.
pub struct GestureArena {
    entries: Vec<Entry>,
    simultaneous: Vec<(ArenaMemberId, ArenaMemberId)>,
    holds: Vec<ArenaMemberId>,
    winners: Vec<ArenaMemberId>,
    contacts: ContactTracker,
    state: ArenaState,
    had_rejection: bool,
    scratch: Vec<RecognizerOutput>,
}

impl Default for GestureArena {
    fn default() -> Self {
        Self::new()
    }
}

impl GestureArena {
    /// Creates an empty open arena.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            simultaneous: Vec::new(),
            holds: Vec::new(),
            winners: Vec::new(),
            contacts: ContactTracker::new(),
            state: ArenaState::Open,
            had_rejection: false,
            scratch: Vec::new(),
        }
    }

    /// Registers a recognizer using its own [`ArenaMember::priority`].
    pub fn add<M: ArenaMember + 'static>(&mut self, member: M) -> ArenaMemberId {
        self.add_boxed(Box::new(member), None)
    }

    /// Registers a recognizer with an explicit priority override (higher wins ties).
    pub fn add_with_priority<M: ArenaMember + 'static>(
        &mut self,
        member: M,
        priority: i32,
    ) -> ArenaMemberId {
        self.add_boxed(Box::new(member), Some(priority))
    }

    /// Registers a boxed [`ArenaMember`] with an optional priority override.
    pub fn add_boxed(
        &mut self,
        member: Box<dyn ArenaMember>,
        priority_override: Option<i32>,
    ) -> ArenaMemberId {
        let id = ArenaMemberId(self.entries.len() as u32);
        self.entries.push(Entry {
            id,
            priority_override,
            status: ArenaMemberStatus::Pending,
            member,
        });
        id
    }

    /// Allows `a` and `b` to win and stream concurrently without rejecting each other.
    /// The relation is symmetric and idempotent.
    pub fn allow_simultaneous(&mut self, a: ArenaMemberId, b: ArenaMemberId) {
        if a == b {
            return;
        }
        let pair = if a < b { (a, b) } else { (b, a) };
        if !self.simultaneous.contains(&pair) {
            self.simultaneous.push(pair);
        }
    }

    /// Returns `true` if `a` and `b` are allowed to be accepted simultaneously (always `true` for
    /// `a == b`).
    pub fn are_simultaneous(&self, a: ArenaMemberId, b: ArenaMemberId) -> bool {
        if a == b {
            return true;
        }
        let pair = if a < b { (a, b) } else { (b, a) };
        self.simultaneous.contains(&pair)
    }

    /// Current arena lifecycle state.
    #[inline]
    pub fn state(&self) -> ArenaState {
        self.state
    }

    /// Live active contacts tracked across all fingers (no two-finger ceiling).
    #[inline]
    pub fn contacts(&self) -> &ContactTracker {
        &self.contacts
    }

    /// Number of registered members in this arena.
    #[inline]
    pub fn member_count(&self) -> usize {
        self.entries.len()
    }

    /// Current status of member `id`, or `None` if `id` is not registered in this arena.
    #[inline]
    pub fn member_status(&self, id: ArenaMemberId) -> Option<ArenaMemberStatus> {
        self.entries.get(id.0 as usize).map(|e| e.status)
    }

    /// Returns `true` if any explicit hold or pending member hold keeps the arena open.
    pub fn is_held(&self) -> bool {
        if !self.holds.is_empty() {
            return true;
        }
        self.entries
            .iter()
            .any(|e| e.status == ArenaMemberStatus::Pending && e.member.wants_hold())
    }

    /// First accepted winner in this competition, if any.
    #[inline]
    pub fn winner(&self) -> Option<ArenaMemberId> {
        self.winners.first().copied()
    }

    /// All accepted winners (multiple when simultaneous pairs are allowed), in acceptance order.
    #[inline]
    pub fn winners(&self) -> &[ArenaMemberId] {
        &self.winners
    }

    /// Earliest finite virtual-clock deadline (in seconds) requested by any `Pending` or
    /// `Accepted` member, suitable for feeding into a runtime wake scheduler.
    pub fn next_deadline(&self) -> Option<f64> {
        let mut best: Option<f64> = None;
        for entry in &self.entries {
            if !matches!(
                entry.status,
                ArenaMemberStatus::Pending | ArenaMemberStatus::Accepted
            ) {
                continue;
            }
            if let Some(d) = entry.member.next_deadline() {
                if d.is_finite() {
                    best = Some(match best {
                        Some(cur) if cur <= d => cur,
                        _ => d,
                    });
                }
            }
        }
        best
    }

    /// Places an explicit hold owned by pending member `id`, preventing automatic sweep until
    /// [`Self::release`], [`Self::resolve`], or [`Self::cancel`].
    pub fn hold(&mut self, id: ArenaMemberId) -> bool {
        let Some(entry) = self.entries.get(id.0 as usize) else {
            return false;
        };
        if entry.status != ArenaMemberStatus::Pending {
            return false;
        }
        if !self.holds.contains(&id) {
            self.holds.push(id);
        }
        if self.state == ArenaState::Closed {
            self.state = ArenaState::Held;
        }
        true
    }

    /// Releases an explicit hold owned by `id`. If the arena was held/closed and no holds remain,
    /// resolves the remaining competition automatically.
    pub fn release(&mut self, id: ArenaMemberId) -> Vec<ArenaOutput> {
        self.holds.retain(|&h| h != id);
        let mut out = Vec::new();
        if !self.is_held() {
            self.try_promote_sole_survivor(&mut out);
            if self.contacts.is_empty()
                && matches!(self.state, ArenaState::Held | ArenaState::Closed)
            {
                self.finish_unheld_release(&mut out);
            }
        }
        out
    }

    /// Explicitly applies an [`ArenaDecision`] for pending member `id`.
    /// Passing [`ArenaDecision::Reject`] removes `id` and hands victory to the last surviving
    /// contender when no hold remains.
    pub fn resolve(&mut self, id: ArenaMemberId, decision: ArenaDecision) -> Vec<ArenaOutput> {
        let mut out = Vec::new();
        let Some(entry) = self.entries.get(id.0 as usize) else {
            return out;
        };
        if entry.status != ArenaMemberStatus::Pending {
            return out;
        }
        match decision {
            ArenaDecision::Pending => {}
            ArenaDecision::Reject => {
                self.reject_member(id, &mut out);
                self.had_rejection = true;
                self.try_promote_sole_survivor(&mut out);
                if self.contacts.is_empty()
                    && !self.is_held()
                    && matches!(self.state, ArenaState::Held | ArenaState::Closed)
                {
                    self.finish_unheld_release(&mut out);
                }
            }
            ArenaDecision::Accept => {
                if self.compatible_with_winners(id) {
                    self.accept_member(id, &mut out);
                    self.reject_incompatible_pending(id, &mut out);
                } else {
                    self.reject_member(id, &mut out);
                    self.had_rejection = true;
                }
                self.try_promote_sole_survivor(&mut out);
                self.refresh_state();
            }
        }
        out
    }

    /// Marks the arena closed to further open contention and awards victory if only one
    /// unheld contender remains.
    pub fn close(&mut self) -> Vec<ArenaOutput> {
        let mut out = Vec::new();
        if self.state == ArenaState::Open {
            self.state = if self.is_held() {
                ArenaState::Held
            } else {
                ArenaState::Closed
            };
        }
        self.try_promote_sole_survivor(&mut out);
        self.refresh_state();
        out
    }

    /// Sweeps undecided members. If any hold is active, defers by entering [`ArenaState::Held`].
    /// Otherwise awards victory to the highest-priority pending survivor (ties broken by earliest
    /// [`ArenaMemberId`]) and rejects non-simultaneous competitors.
    pub fn sweep(&mut self) -> Vec<ArenaOutput> {
        let mut out = Vec::new();
        self.sweep_into(&mut out);
        out
    }

    /// Unconditionally cancels all `Pending` and `Accepted` members, clears all active contacts
    /// and holds, and returns any `Ended { cancelled: true }` outputs emitted by active streams.
    pub fn cancel(&mut self) -> Vec<ArenaOutput> {
        let mut out = Vec::new();
        self.cancel_into(&mut out);
        out
    }

    /// Advances the arena's virtual clock to `now` seconds (zero `Instant::now`).
    pub fn advance_clock(&mut self, now: f64) -> Vec<ArenaOutput> {
        if !now.is_finite() {
            return Vec::new();
        }
        self.dispatch(ArenaEvent::Tick { now })
    }

    /// Delivers a window blur / focus-loss event, cancelling and sweeping all active members.
    pub fn blur(&mut self, now: f64) -> Vec<ArenaOutput> {
        self.dispatch(ArenaEvent::Blur { now })
    }

    /// Dispatches one [`ArenaEvent`] through all active (`Pending` and `Accepted`) members and
    /// applies deterministic arbitration.
    pub fn dispatch(&mut self, event: ArenaEvent) -> Vec<ArenaOutput> {
        let mut out = Vec::new();
        match event {
            ArenaEvent::Blur { .. } => {
                self.cancel_into(&mut out);
                return out;
            }
            ArenaEvent::Tick { now } => {
                if !now.is_finite() {
                    return out;
                }
                self.step_members(&event, true, &mut out);
                if self.contacts.is_empty()
                    && !self.is_held()
                    && matches!(self.state, ArenaState::Held | ArenaState::Closed)
                {
                    self.finish_unheld_release(&mut out);
                } else {
                    self.refresh_state();
                }
            }
            ArenaEvent::Pointer(mut ev) => {
                if !ev.time.is_finite() {
                    return out;
                }
                match ev.kind {
                    ArenaPointerKind::Down => {
                        let Some(pos) = sanitize_pos(ev.pos) else {
                            return out;
                        };
                        ev.pos = pos;
                        let _inserted = self.contacts.down(ev.contact_id, pos, ev.time);
                        let normalized = ArenaEvent::Pointer(ev);
                        self.step_members(&normalized, true, &mut out);
                        self.refresh_state();
                    }
                    ArenaPointerKind::Move => {
                        let Some(pos) = sanitize_pos(ev.pos) else {
                            return out;
                        };
                        ev.pos = pos;
                        if !self.contacts.move_to(ev.contact_id, pos, ev.time) {
                            return out;
                        }
                        let normalized = ArenaEvent::Pointer(ev);
                        self.step_members(&normalized, true, &mut out);
                        self.refresh_state();
                    }
                    ArenaPointerKind::Up => {
                        let Some(removed) = self.contacts.up(ev.contact_id) else {
                            return out;
                        };
                        ev.pos = sanitize_pos(ev.pos).unwrap_or(removed.pos);
                        let normalized = ArenaEvent::Pointer(ev);
                        self.step_members(&normalized, true, &mut out);
                        if self.contacts.is_empty() {
                            if self.is_held() {
                                self.state = ArenaState::Held;
                            } else {
                                self.finish_unheld_release(&mut out);
                            }
                        } else {
                            self.refresh_state();
                        }
                    }
                    ArenaPointerKind::Cancel => {
                        let removed = self.contacts.up(ev.contact_id);
                        if let Some(c) = removed {
                            ev.pos = sanitize_pos(ev.pos).unwrap_or(c.pos);
                        } else if sanitize_pos(ev.pos).is_none() {
                            ev.pos = (0.0, 0.0);
                        }
                        let normalized = ArenaEvent::Pointer(ev);
                        // Never allow a member to newly accept on a cancellation event.
                        self.step_members(&normalized, false, &mut out);
                        if self.contacts.is_empty() {
                            self.cancel_into(&mut out);
                        } else {
                            self.refresh_state();
                        }
                    }
                }
            }
        }
        out
    }

    /// Resets the arena and every registered member to idle so the same configuration can be
    /// reused for the next gesture sequence. Simultaneous-pair rules are preserved.
    pub fn reset(&mut self) {
        for entry in &mut self.entries {
            entry.status = ArenaMemberStatus::Pending;
            entry.member.reset();
        }
        self.holds.clear();
        self.winners.clear();
        self.contacts.clear();
        self.state = ArenaState::Open;
        self.had_rejection = false;
        self.scratch.clear();
    }

    /// Removes all members, simultaneous-pair rules, holds, and active contacts.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.simultaneous.clear();
        self.holds.clear();
        self.winners.clear();
        self.contacts.clear();
        self.state = ArenaState::Open;
        self.had_rejection = false;
        self.scratch.clear();
    }

    fn step_members(&mut self, event: &ArenaEvent, allow_accept: bool, out: &mut Vec<ArenaOutput>) {
        let mut rejects: Vec<ArenaMemberId> = Vec::new();
        let mut accepts: Vec<(i32, ArenaMemberId)> = Vec::new();

        for entry in &mut self.entries {
            if !matches!(
                entry.status,
                ArenaMemberStatus::Pending | ArenaMemberStatus::Accepted
            ) {
                continue;
            }
            self.scratch.clear();
            let decision = entry
                .member
                .on_event(event, &self.contacts, &mut self.scratch);
            for item in self.scratch.drain(..) {
                out.push(ArenaOutput {
                    member: entry.id,
                    output: item,
                });
            }
            if entry.status == ArenaMemberStatus::Pending {
                match decision {
                    ArenaDecision::Pending => {}
                    ArenaDecision::Reject => rejects.push(entry.id),
                    ArenaDecision::Accept if allow_accept => {
                        accepts.push((entry.effective_priority(), entry.id));
                    }
                    ArenaDecision::Accept => {}
                }
            }
        }

        for id in rejects {
            self.reject_member(id, out);
            self.had_rejection = true;
        }

        if !accepts.is_empty() {
            accepts.sort_unstable_by_key(|&(prio, id)| (Reverse(prio), id));
            for (_, id) in accepts {
                let pending = self
                    .entries
                    .get(id.0 as usize)
                    .is_some_and(|e| e.status == ArenaMemberStatus::Pending);
                if !pending {
                    continue;
                }
                if self.compatible_with_winners(id) {
                    self.accept_member(id, out);
                    self.reject_incompatible_pending(id, out);
                } else {
                    self.reject_member(id, out);
                    self.had_rejection = true;
                }
            }
        }

        if allow_accept {
            self.try_promote_sole_survivor(out);
        }
    }

    fn compatible_with_winners(&self, candidate: ArenaMemberId) -> bool {
        self.winners
            .iter()
            .all(|&w| self.are_simultaneous(w, candidate))
    }

    fn accept_member(&mut self, id: ArenaMemberId, out: &mut Vec<ArenaOutput>) {
        self.holds.retain(|&h| h != id);
        if let Some(entry) = self.entries.get_mut(id.0 as usize) {
            if entry.status != ArenaMemberStatus::Pending {
                return;
            }
            entry.status = ArenaMemberStatus::Accepted;
            self.winners.push(id);
            self.scratch.clear();
            entry
                .member
                .on_resolve(ArenaResolution::Accepted, &mut self.scratch);
            for item in self.scratch.drain(..) {
                out.push(ArenaOutput {
                    member: id,
                    output: item,
                });
            }
        }
    }

    fn reject_member(&mut self, id: ArenaMemberId, out: &mut Vec<ArenaOutput>) {
        self.holds.retain(|&h| h != id);
        if let Some(entry) = self.entries.get_mut(id.0 as usize) {
            if entry.status != ArenaMemberStatus::Pending {
                return;
            }
            entry.status = ArenaMemberStatus::Rejected;
            self.scratch.clear();
            entry
                .member
                .on_resolve(ArenaResolution::Rejected, &mut self.scratch);
            for item in self.scratch.drain(..) {
                out.push(ArenaOutput {
                    member: id,
                    output: item,
                });
            }
        }
    }

    fn reject_incompatible_pending(&mut self, winner: ArenaMemberId, out: &mut Vec<ArenaOutput>) {
        let to_reject: Vec<ArenaMemberId> = self
            .entries
            .iter()
            .filter(|e| {
                e.status == ArenaMemberStatus::Pending && !self.are_simultaneous(winner, e.id)
            })
            .map(|e| e.id)
            .collect();
        for id in to_reject {
            self.reject_member(id, out);
            self.had_rejection = true;
        }
    }

    fn try_promote_sole_survivor(&mut self, out: &mut Vec<ArenaOutput>) {
        if !self.winners.is_empty() || self.is_held() {
            return;
        }
        if !self.had_rejection && !matches!(self.state, ArenaState::Closed | ArenaState::Held) {
            return;
        }
        let mut survivor: Option<ArenaMemberId> = None;
        for entry in &self.entries {
            if entry.status == ArenaMemberStatus::Pending {
                if survivor.is_some() {
                    return;
                }
                survivor = Some(entry.id);
            }
        }
        if let Some(id) = survivor {
            self.accept_member(id, out);
            self.refresh_state();
        }
    }

    fn sweep_into(&mut self, out: &mut Vec<ArenaOutput>) {
        if self.is_held() {
            self.state = ArenaState::Held;
            return;
        }
        if !self.winners.is_empty() {
            let remaining: Vec<ArenaMemberId> = self
                .entries
                .iter()
                .filter(|e| e.status == ArenaMemberStatus::Pending)
                .map(|e| e.id)
                .collect();
            for id in remaining {
                self.reject_member(id, out);
            }
            self.state = ArenaState::Resolved;
            return;
        }
        let best = self
            .entries
            .iter()
            .filter(|e| e.status == ArenaMemberStatus::Pending)
            .min_by_key(|e| (Reverse(e.effective_priority()), e.id))
            .map(|e| e.id);
        if let Some(winner) = best {
            self.accept_member(winner, out);
            self.reject_incompatible_pending(winner, out);
            // Any remaining pending members after sweeping all contacts lose if unaccepted.
            if self.contacts.is_empty() {
                let rest: Vec<ArenaMemberId> = self
                    .entries
                    .iter()
                    .filter(|e| e.status == ArenaMemberStatus::Pending)
                    .map(|e| e.id)
                    .collect();
                for id in rest {
                    self.reject_member(id, out);
                }
            }
        }
        self.refresh_state();
    }

    fn finish_unheld_release(&mut self, out: &mut Vec<ArenaOutput>) {
        self.sweep_into(out);
    }

    fn cancel_into(&mut self, out: &mut Vec<ArenaOutput>) {
        self.contacts.clear();
        self.holds.clear();
        self.winners.clear();
        let active: Vec<ArenaMemberId> = self
            .entries
            .iter()
            .filter(|e| {
                matches!(
                    e.status,
                    ArenaMemberStatus::Pending | ArenaMemberStatus::Accepted
                )
            })
            .map(|e| e.id)
            .collect();
        for id in active {
            if let Some(entry) = self.entries.get_mut(id.0 as usize) {
                entry.status = ArenaMemberStatus::Cancelled;
                self.scratch.clear();
                entry
                    .member
                    .on_resolve(ArenaResolution::Cancelled, &mut self.scratch);
                for item in self.scratch.drain(..) {
                    out.push(ArenaOutput {
                        member: id,
                        output: item,
                    });
                }
            }
        }
        self.state = ArenaState::Resolved;
    }

    fn refresh_state(&mut self) {
        let has_pending = self
            .entries
            .iter()
            .any(|e| e.status == ArenaMemberStatus::Pending);
        if !has_pending {
            self.state = ArenaState::Resolved;
        } else if self.is_held() && self.contacts.is_empty() {
            self.state = ArenaState::Held;
        }
    }
}
