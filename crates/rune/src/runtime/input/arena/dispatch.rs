//! Runtime hit-chain dispatch, coordinate mapping, virtual-clock timer stepping, and cancellation
//! for [`super::GestureArena`] (`El::on_gesture_arena`, `El::on_gesture_arena_any`,
//! `El::on_gesture_arena_handler`).

use std::ops::Range;

use crate::Tx;
use crate::input::canvas_input::{GestureArenaFn, GestureArenaSpec};
use crate::runtime::input::action::Action;
use crate::runtime::input::capture;
use crate::runtime::{AppDriver, RuntimeCore};

use super::{
    ArenaMemberId, ArenaMemberStatus, ArenaOutput, ArenaState, GestureArena, RecognizerOutput,
};

mod contacts;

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
    /// Fresh shadow arena built alongside Press 2 during a `Held` window so recognizers that
    /// rejected on Press 1 (`Pan`, `LongPress`, `PinchRotate`) can take over if the held
    /// contenders reject or the standby arena accepts first.
    standby: Option<Box<ActiveArena>>,
    /// Outputs buffered while this arena runs as a standby shadow, flushed on promotion.
    deferred_outputs: Vec<ArenaOutput>,
}

impl ActiveArena {
    #[inline]
    fn holding_members(&self) -> Vec<ArenaMemberId> {
        self.arena
            .entries
            .iter()
            .filter(|e| {
                e.status == ArenaMemberStatus::Pending
                    && (e.member.wants_hold() || self.arena.holds.contains(&e.id))
            })
            .map(|e| e.id)
            .collect()
    }

    #[inline]
    fn any_held_contender_won(&self) -> bool {
        self.held_contenders
            .iter()
            .any(|id| self.arena.winners().contains(id))
    }

    #[inline]
    fn has_pending_held_contender(&self) -> bool {
        self.held_contenders
            .iter()
            .any(|&id| self.arena.member_status(id) == Some(ArenaMemberStatus::Pending))
    }

    #[inline]
    fn next_deadline(&self) -> Option<f64> {
        match (
            self.arena.next_deadline(),
            self.standby.as_deref().and_then(ActiveArena::next_deadline),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    fn window_moved(&mut self, dx: f32, dy: f32) {
        for p in &mut self.participants {
            p.last_window = (p.last_window.0 - dx, p.last_window.1 - dy);
        }
        if let Some(standby) = self.standby.as_deref_mut() {
            standby.window_moved(dx, dy);
        }
    }

    fn rebind_path(&mut self, old: &str, next: &str) {
        for p in &mut self.participants {
            if p.path == old {
                next.clone_into(&mut p.path);
            }
        }
        if let Some(standby) = self.standby.as_deref_mut() {
            standby.rebind_path(old, next);
        }
    }

    #[inline]
    fn map_time(&mut self, time: f64, touch: bool, fallback_clock: f64) -> f64 {
        if !touch {
            return if time.is_finite() { time } else { fallback_clock };
        }
        if !time.is_finite() {
            return fallback_clock;
        }
        let offset = *self.touch_time_offset.get_or_insert(fallback_clock - time);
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
        self.active.as_deref().and_then(ActiveArena::next_deadline)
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
            active.window_moved(dx, dy);
        }
    }

    #[inline]
    pub(in crate::runtime) fn rebind_path(&mut self, old: &str, next: &str) {
        if let Some(active) = self.active.as_deref_mut() {
            active.rebind_path(old, next);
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
