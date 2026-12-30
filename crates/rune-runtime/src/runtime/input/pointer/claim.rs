//! Ancestor drag claiming (`El::claims_drag_axis`): lets an `on_drag` ancestor take over a
//! primary press that began on a descendant once pointer travel crosses the ancestor's
//! `El::drag_threshold` along its axis while that axis leads (under a mouse), or when a finger
//! leaves `TOUCH_SLOP` along that axis (under touch).

use rune_motion::NodeId;

use crate::machine::Effects;

use super::*;

/// One undecided claiming ancestor for a single axis (horizontal or vertical).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct ClaimAxis {
    #[doc(hidden)] pub node: NodeId,
    #[doc(hidden)] pub threshold: f32,
    #[doc(hidden)] pub ratio: f32,
}

#[inline]
pub(crate) fn meets_claim_ratio(dx: f32, dy: f32, horizontal: bool, ratio: f32) -> bool {
    let (major, minor) = if horizontal { (dx.abs(), dy.abs()) } else { (dy.abs(), dx.abs()) };
    if ratio <= 1.0 {
        major > minor
    } else if !ratio.is_finite() {
        false
    } else {
        major >= ratio * minor
    }
}

/// Undecided claiming ancestors discovered on the first displaced pointer move of a press.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct ClaimCandidates {
    #[doc(hidden)] pub horizontal: Option<ClaimAxis>,
    #[doc(hidden)] pub vertical: Option<ClaimAxis>,
}

/// How a held primary press stands against ancestor [`crate::El::claims_drag_axis`] elements.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum DragClaim {
    /// Not yet evaluated (no displaced move has arrived since press-down).
    #[default]
    Unchecked,
    /// Waiting for pointer travel to exceed an undecided claiming ancestor's threshold.
    Pending(ClaimCandidates),
    /// Decided: ineligible, no claiming ancestors, all axes yielded, or an ancestor claimed.
    Settled,
}

/// Events fed into [`step_claim`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum ClaimEvent {
    /// First displaced move resolved the innermost eligible claiming ancestors (if any).
    Discover(ClaimCandidates),
    /// Pointer moved `(dx, dy)` points from the press origin.
    Move { dx: f32, dy: f32 },
    /// Press ended, cancelled, or became ineligible.
    Settle,
}

/// Side effect requested by [`step_claim`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ClaimEffect {
    /// Transfer the held press to `node`'s `on_drag` along `horizontal`.
    Claim { node: NodeId, horizontal: bool },
}

/// Pure transition function for ancestor drag claiming.
#[doc(hidden)] pub fn step_claim(state: &mut DragClaim, event: ClaimEvent) -> Effects<ClaimEffect> {
    match (*state, event) {
        (_, ClaimEvent::Settle) => {
            *state = DragClaim::Settled;
            Effects::none()
        }
        (DragClaim::Unchecked, ClaimEvent::Discover(candidates)) => {
            *state = if candidates.horizontal.is_some() || candidates.vertical.is_some() {
                DragClaim::Pending(candidates)
            } else {
                DragClaim::Settled
            };
            Effects::none()
        }
        (DragClaim::Pending(mut c), ClaimEvent::Move { dx, dy }) => {
            let ax = dx.abs();
            let ay = dy.abs();
            if let Some(h) = c.horizontal {
                if ax > h.threshold && meets_claim_ratio(dx, dy, true, h.ratio) {
                    *state = DragClaim::Settled;
                    return Effects::one(ClaimEffect::Claim { node: h.node, horizontal: true });
                }
                if ay > h.threshold {
                    c.horizontal = None;
                }
            }
            if let Some(v) = c.vertical {
                if ay > v.threshold && meets_claim_ratio(dx, dy, false, v.ratio) {
                    *state = DragClaim::Settled;
                    return Effects::one(ClaimEffect::Claim { node: v.node, horizontal: false });
                }
                if ax > v.threshold {
                    c.vertical = None;
                }
            }
            *state = if c.horizontal.is_some() || c.vertical.is_some() {
                DragClaim::Pending(c)
            } else {
                DragClaim::Settled
            };
            Effects::none()
        }
        _ => Effects::none(),
    }
}

impl RuntimeCore {
    /// Evaluates mouse [`El::claims_drag_axis`] on a held press at window point `(x, y)`.
    /// Returns `true` if a claiming ancestor took over the press and queued its `Phase::Down`.
    #[doc(hidden)] pub fn try_claim_mouse_drag(&mut self, x: f32, y: f32) -> bool {
        let Some(held) = self.pointer.press.held() else { return false };
        if matches!(held.claim, DragClaim::Settled) {
            return false;
        }
        let (dx, dy) = (x - held.at.0, y - held.at.1);
        if dx == 0.0 && dy == 0.0 {
            return false;
        }
        if matches!(held.claim, DragClaim::Unchecked) {
            let candidates = self.discover_mouse_claim_candidates();
            let Some(held) = self.pointer.press.held_mut() else { return false };
            let _ = step_claim(&mut held.claim, ClaimEvent::Discover(candidates));
            if matches!(held.claim, DragClaim::Settled) {
                return false;
            }
        }
        let Some(held) = self.pointer.press.held_mut() else { return false };
        let effects = step_claim(&mut held.claim, ClaimEvent::Move { dx, dy });
        let mut claimed = false;
        for effect in effects {
            let ClaimEffect::Claim { node, horizontal } = effect;
            claimed |= self.claim_press_drag(node, horizontal);
        }
        claimed
    }

    /// Validates the currently held mouse press target for ancestor claiming, returning its live
    /// node index and optional axis restriction (`Some(!child_axis)` when the target has its own
    /// `on_drag` and declared `child_axis` via [`El::claims_drag_axis`], or `None` when any axis
    /// may claim). Returns `None` if the held press cannot be claimed under a mouse.
    fn mouse_claim_target(&self) -> Option<(usize, Option<bool>)> {
        let held = self.pointer.press.held()?;
        if held.touch
            || held.button != crate::PointerButton::Primary
            || held.modified_press.is_some()
            || held.drag_out.is_some()
            || held.hit == capture::Hit::Cancelled
            || self.edit.input_click.captured()
            || self.edit.selectable.phase.drag_active()
            || self.edit.text_drag.is_engaged()
        {
            return None;
        }
        let i = self.live_index(&held.path)?;
        let n = self.tree.node(i);
        if self.drags_out(n)
            || n.handlers.app_drag.is_some()
            || self.is_selectable(i)
            || self.textbox_input(i).is_some()
        {
            return None;
        }
        let only_axis = if held.drag_handler.is_some() || n.handlers.on_drag.is_some() {
            Some(!n.handlers.claims_drag_axis?)
        } else {
            None
        };
        Some((i, only_axis))
    }

    /// Resolves the innermost eligible horizontal and vertical claiming ancestors of the current
    /// held mouse press, or empty candidates if the press cannot be claimed.
    ///
    /// A descendant with its own `on_drag` keeps its press unless it declares an axis via
    /// [`El::claims_drag_axis`], in which case only orthogonal claiming ancestors (`!axis`) may
    /// compete and claim the press.
    fn discover_mouse_claim_candidates(&self) -> ClaimCandidates {
        let Some((i, only_axis)) = self.mouse_claim_target() else {
            return ClaimCandidates::default();
        };
        let n = self.tree.node(i);
        let mut candidates = ClaimCandidates::default();
        let mut p = n.parent();
        while let Some(a) = p {
            if !self.subtree_exiting(a)
                && !self.subtree_unmounted(a)
                && self.allowed(a)
                && self.drags_with(a, crate::PointerButton::Primary)
                && let Some(axis) = self.tree.node(a).handlers.claims_drag_axis
                && only_axis.is_none_or(|want| want == axis)
            {
                let slot = if axis { &mut candidates.horizontal } else { &mut candidates.vertical };
                if slot.is_none() {
                    let threshold = self.tree.node(a)
                        .handlers
                        .drag_threshold
                        .unwrap_or(crate::drag_out::DRAG_THRESHOLD);
                    let ratio = self.tree.node(a).handlers.claims_drag_axis_ratio.unwrap_or(1.0);
                    *slot = Some(ClaimAxis { node: self.tree.node(a).id, threshold, ratio });
                }
                if only_axis.is_some() || (candidates.horizontal.is_some() && candidates.vertical.is_some()) {
                    break;
                }
            }
            p = self.tree.node(a).parent();
        }
        candidates
    }

    fn encloses_scroll(&self, ancestor: usize, scroll: Option<NodeId>) -> bool {
        scroll
            .and_then(|sid| self.tree.slot_of_id(sid))
            .is_some_and(|si| si != ancestor && self.node_holds(ancestor, si))
    }

    /// Effective touch drag axis at slop exit: starts from [`Self::press_drag_axis`], and when the
    /// held direct `on_drag` node declares [`El::claims_drag_axis`] for `horizontal` while
    /// strictly enclosing `same_axis_scroll` (a touch that fell through a gap or non-pressable
    /// child inside the scroller), flips to `Some(!horizontal)` so the inner same-axis scroller
    /// pans first — matching [`Self::touch_drag_claim`] for presses on interactive children.
    pub(crate) fn effective_touch_drag_axis(
        &self,
        horizontal: bool,
        same_axis_scroll: Option<NodeId>,
        delta: (f32, f32),
    ) -> Option<bool> {
        let axis = self.press_drag_axis()?;
        if axis == horizontal
            && let Some((h, app_drag)) = self.press_drag_source()
            && !app_drag
            && h.claims_drag_axis == Some(horizontal)
        {
            let fails_ratio = h.claims_drag_axis_ratio
                .is_some_and(|r| !meets_claim_ratio(delta.0, delta.1, horizontal, r));
            let encloses = self.pointer.press.path()
                .and_then(|p| self.live_index(p))
                .is_some_and(|held_idx| self.encloses_scroll(held_idx, same_axis_scroll));
            if fails_ratio || encloses {
                return Some(!horizontal);
            }
        }
        Some(axis)
    }

    /// Whether `i` is a primary `on_drag` element whose [`El::claims_drag_axis`] can be reclaimed
    /// cleanly out of `Mode::Caught` by [`Self::touch_drag_claim_at`] without losing `drag_out`,
    /// an in-app payload drag, or a conflicting [`El::touch_drag_axis`] constraint.
    fn is_reclaimable_claims_ancestor(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        let h = &*n.handlers;
        let Some(claim_axis) = h.claims_drag_axis else { return false };
        !self.drags_out(n)
            && h.app_drag.is_none()
            && self.drags_with(i, crate::PointerButton::Primary)
            && h.touch_drag_axis.is_none_or(|a| a == claim_axis)
    }

    /// Whether hitting primary target `ti` when touching down on coasting/rebounding scroll
    /// viewport `caught_id` should bypass `Mode::Caught` and run normal `press_down`.
    ///
    /// A touch that falls through non-pressable content inside `caught_id` to a strict ancestor
    /// with neither `on_drag` nor `drag_payload`, or to a reclaimable [`El::claims_drag_axis`]
    /// ancestor (see [`Self::is_reclaimable_claims_ancestor`]), still enters `Mode::Caught`.
    /// Ancestors with `touch_drag_axis` only, `drag_payload` sources, unconstrained `on_drag`, or
    /// conflicting `touch_drag_axis`/`claims_drag_axis` keep the existing bypass so their direct
    /// drag is never trapped in `Mode::Caught`.
    pub(crate) fn touch_target_bypasses_catch(&self, ti: usize, caught_id: NodeId, horizontal: bool) -> bool {
        if self.bare_resize_edge(ti).is_some() || self.bare_drag_region(ti) {
            return true;
        }
        let Some(ci) = self.tree.slot_of_id(caught_id) else { return true };
        if self.node_holds(ci, ti) {
            return self.has_direct_drag_in_subtree(ti, ci, horizontal);
        }
        if ti == ci || !self.node_holds(ti, ci) {
            return true;
        }
        let h = &*self.tree.node(ti).handlers;
        let has_payload = h.app_drag.as_ref().is_some_and(|s| s.payload.is_some());
        if h.on_drag.is_none() && !has_payload {
            return false;
        }
        !self.is_reclaimable_claims_ancestor(ti)
    }

    fn claiming_ancestor(
        &self,
        start: usize,
        horizontal: bool,
        same_axis_scroll: Option<NodeId>,
        delta: (f32, f32),
    ) -> Option<NodeId> {
        let mut p = self.tree.node(start).parent();
        while let Some(a) = p {
            let ah = &*self.tree.node(a).handlers;
            if !self.subtree_exiting(a)
                && !self.subtree_unmounted(a)
                && self.allowed(a)
                && self.drags_with(a, crate::PointerButton::Primary)
                && ah.claims_drag_axis == Some(horizontal)
                && ah.touch_drag_axis.is_none_or(|t| t == horizontal)
            {
                if self.encloses_scroll(a, same_axis_scroll) {
                    return None;
                }
                if ah.claims_drag_axis_ratio
                    .is_none_or(|r| meets_claim_ratio(delta.0, delta.1, horizontal, r))
                {
                    return Some(self.tree.node(a).id);
                }
            }
            p = self.tree.node(a).parent();
        }
        None
    }

    /// Resolves the innermost live, allowed [`El::claims_drag_axis`] ancestor for `horizontal`
    /// when a touch finger leaves `TOUCH_SLOP`, yielding to `same_axis_scroll` if that scroll
    /// viewport sits strictly inside the claiming ancestor. A draggable descendant with an
    /// orthogonal [`El::touch_drag_axis`] (`!horizontal`) yields so the ancestor can claim.
    #[doc(hidden)] pub fn touch_drag_claim(
        &self,
        horizontal: bool,
        same_axis_scroll: Option<NodeId>,
        delta: (f32, f32),
    ) -> Option<NodeId> {
        let held = self.pointer.press.held()?;
        if held.button != crate::PointerButton::Primary
            || held.drag_out.is_some()
            || held.hit == capture::Hit::Cancelled
        {
            return None;
        }
        let i = self.live_index(&held.path)?;
        let n = self.tree.node(i);
        if self.drags_out(n) {
            return None;
        }
        let yields_axis = self.press_drag_axis() == Some(!horizontal);
        if !yields_axis
            && (held.drag_handler.is_some() || n.handlers.on_drag.is_some() || n.handlers.app_drag.is_some())
        {
            return None;
        }
        self.claiming_ancestor(i, horizontal, same_axis_scroll, delta)
    }

    /// Like [`Self::touch_drag_claim`] for a `Mode::Caught` touch where `press_down` was skipped:
    /// resolves a perpendicular [`El::claims_drag_axis`] ancestor from `origin` without requiring
    /// a pre-existing held press on the child.
    #[doc(hidden)] pub fn touch_drag_claim_at(
        &self,
        origin: (f32, f32),
        horizontal: bool,
        same_axis_scroll: Option<NodeId>,
        delta: (f32, f32),
    ) -> Option<NodeId> {
        let start = match (self.primary_target(origin.0, origin.1), self.chain_start(origin.0, origin.1)) {
            (Some(ti), Some(cs)) if ti != cs && self.node_holds(ti, cs) => {
                let tn = self.tree.node(ti);
                let th = &*tn.handlers;
                if self.drags_out(tn) || th.app_drag.is_some() {
                    return None;
                }
                if th.on_drag.is_some() {
                    let tn_axis = th.touch_drag_axis.or(th.claims_drag_axis);
                    if self.is_reclaimable_claims_ancestor(ti) && tn_axis == Some(horizontal) {
                        cs
                    } else if tn_axis == Some(!horizontal) {
                        return self.claiming_ancestor(ti, horizontal, same_axis_scroll, delta);
                    } else {
                        return None;
                    }
                } else {
                    cs
                }
            }
            (Some(ti), _) => ti,
            (None, Some(cs)) => cs,
            (None, None) => return None,
        };
        let n = self.tree.node(start);
        if self.drags_out(n) || n.handlers.on_drag.is_some() || n.handlers.app_drag.is_some() {
            return None;
        }
        self.claiming_ancestor(start, horizontal, same_axis_scroll, delta)
    }

    /// Queues one cancelled `Phase::Up` for an active descendant `on_drag` without dropping the
    /// held press, used when an orthogonal `touch_drag_axis` or `claims_drag_axis` child yields to
    /// a claiming ancestor.
    fn queue_cancelled_held_drag(&mut self) {
        let Some(held) = self.pointer.press.held() else { return };
        let Some(fallback) = held.drag_handler.clone() else { return };
        let live = self.node_index(&held.path).filter(|&i| self.drags_with(i, held.button));
        let handler = live.and_then(|i| self.tree.node(i).handlers.on_drag.clone()).unwrap_or(fallback);
        let node_path = live.map_or_else(|| types::NodePath::from(held.path.as_str()), |i| self.tree.node(i).path.clone());
        let (path, at, button, activation, prev_drag, time) =
            (held.path.clone(), held.at, held.button, held.activation, held.drag, self.sample_drag_time(&held.vel));
        let (x, y) = self.pointer.pos.unwrap_or(at);
        let (dx, dy) = (x - at.0, y - at.1);
        let [lx, ly] = match live {
            Some(i) if self.tree.built || self.tree.built_id_at(i) == Some(self.tree.node(i).id) => self.to_local(i, x, y),
            _ => [prev_drag.start_x + dx, prev_drag.start_y + dy],
        };
        let screen = self.screen_at(x, y);
        let telemetry = self.pointer.drag_telemetry(prev_drag.telemetry);
        let d = Drag { phase: Phase::Up, x: lx, y: ly, dx, dy, cancelled: true, escaped: false, window: [x, y], screen, velocity: [0.0; 2], time, frame_id: self.frame.active_frame_id(), telemetry, ..prev_drag };
        self.stop_drag_edge_scroll();
        self.pointer.push_drag_gone(path, handler);
        self.frame.queue.push_press(Action::Drag(node_path, d, button), activation);
    }

    /// Transfers the held primary press from its pressed descendant to claiming ancestor `node`:
    /// cancels any active descendant `on_drag` (delivering one cancelled `Phase::Up`) or pending
    /// in-app payload drag, drops the descendant's press without firing `on_press` or changing
    /// focus, clears its pressed visual state, and queues `Phase::Down` at the original press
    /// origin.
    #[doc(hidden)] pub fn claim_press_drag(&mut self, node: NodeId, horizontal: bool) -> bool {
        self.claim_press_drag_at(node, horizontal, None)
    }

    /// Like [`Self::claim_press_drag`], also supporting a perpendicular `Mode::Caught` claim when
    /// no child `Held` press exists yet (starting a paired primary touch drag on `node` at
    /// `origin`).
    #[doc(hidden)] pub fn claim_press_drag_at(
        &mut self,
        node: NodeId,
        horizontal: bool,
        origin: Option<(f32, f32)>,
    ) -> bool {
        let Some(ai) = self.tree.slot_of_id(node) else { return false };
        if self.subtree_exiting(ai)
            || self.subtree_unmounted(ai)
            || !self.allowed(ai)
            || !self.drags_with(ai, crate::PointerButton::Primary)
            || self.tree.node(ai).handlers.claims_drag_axis != Some(horizontal)
        {
            return false;
        }
        let Some(handler) = self.tree.node(ai).handlers.on_drag.clone() else { return false };
        if let Some((at, touch, activation, press_mods, down_time)) = self
            .pointer
            .press
            .held()
            .map(|h| (h.at, h.touch, h.activation, h.drag.press_mods, h.drag.time))
        {
            if !touch {
                let Some((ci, only_axis)) = self.mouse_claim_target() else { return false };
                if only_axis.is_some_and(|want| want != horizontal)
                    || ci == ai
                    || !self.node_holds(ai, ci)
                {
                    return false;
                }
            }
            if self.pointer.app_drag.is_pending() {
                self.cancel_app_drag_with(false);
            }
            self.queue_cancelled_held_drag();
            let path = self.tree.node(ai).path.clone();
            let down = Drag { press_mods, time: down_time, ..self.down_drag(ai, at.0, at.1, 1, touch) };
            let Some(held) = self.pointer.press.held_mut() else { return false };
            held.path = path.to_string();
            held.drag = down;
            held.hit = capture::Hit::down(false);
            held.moved = true;
            held.click_slop = None;
            held.drag_out = None;
            held.link = None;
            held.pressed_on_down = false;
            held.drag_handler = Some(handler);
            held.claim = DragClaim::Settled;
            held.press_visual_due = None;
            self.pointer.hover_dirty = true;
            self.pointer.end_press_repeat();
            self.begin_pressing_observer();
            self.frame.queue.push_press(Action::Drag(path, down, crate::PointerButton::Primary), activation);
            return true;
        }
        let Some(at) = origin else { return false };
        let now = self.input_clock();
        let press_mods = self.pointer.touch.down_mods;
        let down_time = self.pointer.touch.down_time;
        let path = self.tree.node(ai).path.clone();
        let down = Drag { press_mods, time: down_time, ..self.down_drag(ai, at.0, at.1, 1, true) };
        self.pointer.note_primary_down(true);
        let mut held = capture::Held::new(path.to_string(), down, crate::PointerButton::Primary, at, now, false, None)
            .drag_handler(Some(handler))
            .velocity(self.start_drag_velocity(true));
        held.touch = true;
        held.moved = true;
        held.claim = DragClaim::Settled;
        self.pointer.hold_press(held);
        self.pointer.hover_dirty = true;
        self.pointer.end_press_repeat();
        self.begin_pressing_observer();
        self.frame.queue.push_press(Action::Drag(path, down, crate::PointerButton::Primary), None);
        true
    }
}
